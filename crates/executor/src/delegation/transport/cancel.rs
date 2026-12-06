use super::*;

impl DurablePeerTransport {
    /// Deliver at most one cancellation request for an accepted remote task.
    /// Intent and a delivery claim are durable before the adapter call. A lost
    /// response or crash after that claim remains uncertain and is never
    /// automatically resent.
    pub async fn cancel_task(
        &self,
        registry: &ApprovedPeerRegistry,
        agent_id: &str,
        skill: &str,
        parent: &VerifiedExecutionContext,
        permits: &[PermitReference],
        submission_id: Uuid,
    ) -> Result<PeerCancelReceipt, PeerTransportError> {
        let (binding, reference, send_key, send) = self
            .authorized_existing(registry, agent_id, skill, parent, permits, submission_id)
            .await?;
        let SendState::Accepted {
            task: accepted_task,
            source_context,
            ..
        } = &send.state
        else {
            return Err(PeerTransportError::Conflict);
        };
        let requested_at_ms = self.dependencies.clock.now().timestamp_millis();
        if requested_at_ms < 0 {
            return Err(PeerTransportError::Invalid);
        }
        let final_task = accepted_task
            .status
            .state
            .is_terminal()
            .then(|| accepted_task.clone());
        let candidate = CancelRecord {
            schema: 1,
            submission_id,
            cancellation_id: cancellation_id(submission_id),
            binding_digest: binding.digest().into(),
            adapter_revision: self.adapter.revision().into(),
            endpoint: binding.endpoint().into(),
            transport: binding.transport().into(),
            source_context: source_context.clone(),
            task_id: accepted_task.id.clone(),
            requested_at_ms,
            state: final_task.map_or(CancelState::Registered, |task| CancelState::Reconciled {
                task,
            }),
        };
        let key = Self::cancel_key(&reference, candidate.cancellation_id);
        let created = self
            .dependencies
            .state
            .check_and_set(&key, &self.encode_cancel(&candidate)?, None)
            .await
            .map_err(|_| PeerTransportError::Unavailable)?;
        let mut receipt = if created && matches!(candidate.state, CancelState::Registered) {
            self.claim_and_cancel(&key, &candidate, accepted_task)
                .await?
        } else if created {
            Self::cancel_receipt(&candidate)
        } else {
            let (current, _) = self
                .load_cancel_versioned(&key)
                .await?
                .ok_or(PeerTransportError::Unavailable)?;
            self.same_cancel_intent(&current, &candidate)?;
            if matches!(current.state, CancelState::Registered) {
                self.claim_and_cancel(&key, &current, accepted_task).await?
            } else {
                Self::cancel_receipt(&current)
            }
        };
        if !created
            && matches!(
                receipt.status,
                PeerCancelStatus::Uncertain | PeerCancelStatus::Restricted { .. }
            )
            && let Ok(refreshed) = self
                .refresh_task(registry, agent_id, skill, parent, permits, submission_id)
                .await
            && let PeerSendStatus::Accepted { task: observed, .. } = refreshed.status
            && valid_task_progress(accepted_task, &observed)
        {
            if observed.status.state.is_terminal() {
                receipt = self
                    .reconcile_cancel(&key, &candidate, observed.as_ref())
                    .await?;
            } else if matches!(receipt.status, PeerCancelStatus::Restricted { .. }) {
                receipt = self
                    .refresh_restricted_cancel(&key, &candidate, observed.as_ref())
                    .await?;
            }
        }
        if let PeerCancelStatus::Reconciled { task } = &receipt.status {
            self.persist_final_task(&send_key, binding, &reference, submission_id, task)
                .await?;
        }
        Ok(receipt)
    }

    pub(super) async fn authorized_existing<'a>(
        &self,
        registry: &'a ApprovedPeerRegistry,
        agent_id: &str,
        skill: &str,
        parent: &VerifiedExecutionContext,
        permits: &[PermitReference],
        submission_id: Uuid,
    ) -> Result<
        (
            &'a ApprovedPeerBinding,
            ExecutionContextReference,
            StateKey,
            SendRecord,
        ),
        PeerTransportError,
    > {
        let binding = registry
            .bindings
            .get(&(agent_id.into(), skill.into()))
            .ok_or(PeerTransportError::Refused)?;
        if binding.digest() != self.adapter.binding_digest()
            || registry
                .inspect_binding(binding, self.dependencies.clock.as_ref())
                .await
                .map_err(|error| Self::discovery_error(&error))?
                .is_none()
        {
            return Err(PeerTransportError::Refused);
        }
        binding
            .check_source(
                &self.dependencies.coordinator,
                parent,
                permits,
                self.dependencies.clock.as_ref(),
            )
            .await
            .map_err(|_| PeerTransportError::Refused)?;
        let reference = parent
            .reference()
            .map_err(|_| PeerTransportError::Invalid)?;
        let key = StateKey::new(
            reference.namespace(),
            reference.tenant(),
            KeyKind::Custom(PEER_SEND_KIND.into()),
            submission_id.to_string(),
        );
        let (record, _) = self
            .load_versioned(&key)
            .await?
            .ok_or(PeerTransportError::Conflict)?;
        self.authorize_existing(&record, binding, &reference, submission_id)?;
        Ok((binding, reference, key, record))
    }

    pub(super) async fn claim_and_cancel(
        &self,
        key: &StateKey,
        expected: &CancelRecord,
        current_task: &Task,
    ) -> Result<PeerCancelReceipt, PeerTransportError> {
        let (current, version) = self
            .load_cancel_versioned(key)
            .await?
            .ok_or(PeerTransportError::Unavailable)?;
        self.same_cancel_intent(&current, expected)?;
        if !matches!(current.state, CancelState::Registered) {
            return Ok(Self::cancel_receipt(&current));
        }
        let mut claimed = current.clone();
        claimed.state = CancelState::Delivering {
            claim_id: Uuid::new_v4(),
        };
        match self
            .dependencies
            .state
            .compare_and_swap(key, version, &self.encode_cancel(&claimed)?, None)
            .await
            .map_err(|_| PeerTransportError::Unavailable)?
        {
            CasResult::Ok => {}
            CasResult::Conflict { .. } => {
                let (record, _) = self
                    .load_cancel_versioned(key)
                    .await?
                    .ok_or(PeerTransportError::Unavailable)?;
                self.same_cancel_intent(&record, expected)?;
                return Ok(Self::cancel_receipt(&record));
            }
        }
        let delivery = tokio::time::timeout(
            self.timeout,
            self.adapter.cancel_task(PeerTaskRequest {
                endpoint: &claimed.endpoint,
                transport: &claimed.transport,
                source_context: &claimed.source_context,
                task_id: &claimed.task_id,
                progress_cursor: None,
            }),
        )
        .await;
        let state = match delivery {
            Ok(Ok(PeerCancelDisposition::Unsupported)) => CancelState::Unsupported,
            Ok(Ok(PeerCancelDisposition::Rejected { code })) if valid_text(&code) => {
                CancelState::Rejected { code }
            }
            Ok(Ok(PeerCancelDisposition::Restricted { task }))
                if !task.status.state.is_terminal() && valid_task_progress(current_task, &task) =>
            {
                CancelState::Restricted { task }
            }
            Ok(Ok(PeerCancelDisposition::Final { task }))
                if task.status.state.is_terminal() && valid_task_progress(current_task, &task) =>
            {
                CancelState::Reconciled { task }
            }
            _ => CancelState::Uncertain,
        };
        let mut settled = claimed;
        settled.state = state;
        let encoded = self
            .encode_cancel(&settled)
            .map_err(|_| PeerTransportError::Unavailable)?;
        match self
            .dependencies
            .state
            .compare_and_swap(key, version + 1, &encoded, None)
            .await
            .map_err(|_| PeerTransportError::Unavailable)?
        {
            CasResult::Ok => Ok(Self::cancel_receipt(&settled)),
            CasResult::Conflict { .. } => {
                let (record, _) = self
                    .load_cancel_versioned(key)
                    .await?
                    .ok_or(PeerTransportError::Unavailable)?;
                self.same_cancel_intent(&record, expected)?;
                Ok(Self::cancel_receipt(&record))
            }
        }
    }

    pub(super) async fn reconcile_cancel(
        &self,
        key: &StateKey,
        expected: &CancelRecord,
        final_task: &Task,
    ) -> Result<PeerCancelReceipt, PeerTransportError> {
        for _ in 0..16 {
            let (current, version) = self
                .load_cancel_versioned(key)
                .await?
                .ok_or(PeerTransportError::Unavailable)?;
            self.same_cancel_intent(&current, expected)?;
            match current.state {
                CancelState::Uncertain
                | CancelState::Delivering { .. }
                | CancelState::Restricted { .. } => {}
                _ => return Ok(Self::cancel_receipt(&current)),
            }
            if !final_task.status.state.is_terminal()
                || final_task.id != current.task_id
                || final_task.namespace != current.source_context.namespace()
                || final_task.tenant != current.source_context.tenant()
            {
                return Err(PeerTransportError::Conflict);
            }
            let mut next = current;
            next.state = CancelState::Reconciled {
                task: Box::new(final_task.clone()),
            };
            let encoded = self
                .encode_cancel(&next)
                .map_err(|_| PeerTransportError::Unavailable)?;
            if matches!(
                self.dependencies
                    .state
                    .compare_and_swap(key, version, &encoded, None)
                    .await
                    .map_err(|_| PeerTransportError::Unavailable)?,
                CasResult::Ok
            ) {
                return Ok(Self::cancel_receipt(&next));
            }
        }
        Err(PeerTransportError::Unavailable)
    }

    pub(super) async fn refresh_restricted_cancel(
        &self,
        key: &StateKey,
        expected: &CancelRecord,
        observed: &Task,
    ) -> Result<PeerCancelReceipt, PeerTransportError> {
        for _ in 0..16 {
            let (current, version) = self
                .load_cancel_versioned(key)
                .await?
                .ok_or(PeerTransportError::Unavailable)?;
            self.same_cancel_intent(&current, expected)?;
            let CancelState::Restricted { task } = &current.state else {
                return Ok(Self::cancel_receipt(&current));
            };
            if observed.status.state.is_terminal() || !valid_task_progress(task, observed) {
                return Err(PeerTransportError::Conflict);
            }
            let mut next = current;
            next.state = CancelState::Restricted {
                task: Box::new(observed.clone()),
            };
            let encoded = self
                .encode_cancel(&next)
                .map_err(|_| PeerTransportError::Unavailable)?;
            if matches!(
                self.dependencies
                    .state
                    .compare_and_swap(key, version, &encoded, None)
                    .await
                    .map_err(|_| PeerTransportError::Unavailable)?,
                CasResult::Ok
            ) {
                return Ok(Self::cancel_receipt(&next));
            }
        }
        Err(PeerTransportError::Unavailable)
    }
}
