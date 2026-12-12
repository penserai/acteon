use super::*;

impl DurablePeerTransport {
    /// Resolve the exact active `AuthRequired` challenge for an accepted peer
    /// task. The source persists only an opaque challenge selector. The target
    /// keeps credentials and verifier evidence, and an ambiguous delivery is
    /// reconciled by observation without automatically replaying the verifier.
    pub async fn resolve_authorization(
        &self,
        registry: &ApprovedPeerRegistry,
        agent_id: &str,
        skill: &str,
        parent: &VerifiedExecutionContext,
        permits: &[PermitReference],
        input: PeerAuthorizationInput<'_>,
    ) -> Result<PeerAuthorizationReceipt, PeerTransportError> {
        if !valid_text(input.challenge_id) {
            return Err(PeerTransportError::Invalid);
        }
        let (binding, reference, send_key, send) = self
            .authorized_existing(
                registry,
                agent_id,
                skill,
                parent,
                permits,
                input.submission_id,
            )
            .await?;
        let SendState::Accepted {
            task: current_task,
            source_context,
            progress_cursor,
        } = &send.state
        else {
            return Err(PeerTransportError::Conflict);
        };
        let id = authorization_id(input.submission_id, input.challenge_id);
        let key = Self::authorization_key(&reference, id);
        if let Some((record, _)) = self.load_authorization_versioned(&key).await? {
            self.authorize_existing_authorization(
                &record,
                binding,
                source_context,
                &current_task.id,
                &input,
            )?;
            let mut receipt = self.claim_or_receipt(&key, &record).await?;
            if matches!(receipt.status, PeerAuthorizationStatus::Uncertain) {
                receipt = self
                    .reconcile_authorization(
                        registry,
                        (agent_id, skill),
                        parent,
                        permits,
                        (&key, &record),
                    )
                    .await?;
            }
            self.persist_if_resolved(&send_key, binding, &reference, &record, &receipt)
                .await?;
            return Ok(receipt);
        }
        if current_task.status.state != TaskState::AuthRequired
            || current_task.pending_approval_id.as_deref() != Some(input.challenge_id)
        {
            return Err(PeerTransportError::Conflict);
        }
        let requested_at_ms = self.dependencies.clock.now().timestamp_millis();
        if requested_at_ms < 0 {
            return Err(PeerTransportError::Invalid);
        }
        let candidate = AuthorizationRecord {
            schema: 1,
            submission_id: input.submission_id,
            authorization_id: id,
            binding_digest: binding.digest().into(),
            adapter_revision: self.adapter.revision().into(),
            endpoint: binding.endpoint().into(),
            transport: binding.transport().into(),
            source_context: source_context.clone(),
            task_id: current_task.id.clone(),
            challenge_id: input.challenge_id.into(),
            prior_task: current_task.clone(),
            prior_progress_cursor: progress_cursor.clone(),
            requested_at_ms,
            state: AuthorizationState::Registered,
        };
        let created = self
            .dependencies
            .state
            .check_and_set(&key, &self.encode_authorization(&candidate)?, None)
            .await
            .map_err(|_| PeerTransportError::Unavailable)?;
        let receipt = if created {
            self.claim_and_authorize(&key, &candidate).await?
        } else {
            let (record, _) = self
                .load_authorization_versioned(&key)
                .await?
                .ok_or(PeerTransportError::Unavailable)?;
            self.same_authorization_intent(&record, &candidate)?;
            self.claim_or_receipt(&key, &record).await?
        };
        self.persist_if_resolved(&send_key, binding, &reference, &candidate, &receipt)
            .await?;
        Ok(receipt)
    }

    async fn claim_or_receipt(
        &self,
        key: &StateKey,
        record: &AuthorizationRecord,
    ) -> Result<PeerAuthorizationReceipt, PeerTransportError> {
        if matches!(record.state, AuthorizationState::Registered) {
            self.claim_and_authorize(key, record).await
        } else {
            Ok(Self::authorization_receipt(record))
        }
    }

    async fn persist_if_resolved(
        &self,
        send_key: &StateKey,
        binding: &ApprovedPeerBinding,
        reference: &ExecutionContextReference,
        record: &AuthorizationRecord,
        receipt: &PeerAuthorizationReceipt,
    ) -> Result<(), PeerTransportError> {
        if let PeerAuthorizationStatus::Resolved {
            task,
            progress_cursor,
        } = &receipt.status
        {
            self.persist_authorized_task(
                send_key,
                binding,
                reference,
                record,
                task,
                progress_cursor,
            )
            .await?;
        }
        Ok(())
    }

    // Keep intent construction, durable claim selection, and accepted-snapshot
    // projection together so their fail-closed ordering remains reviewable.
    pub(super) async fn claim_and_authorize(
        &self,
        key: &StateKey,
        expected: &AuthorizationRecord,
    ) -> Result<PeerAuthorizationReceipt, PeerTransportError> {
        let (current, version) = self
            .load_authorization_versioned(key)
            .await?
            .ok_or(PeerTransportError::Unavailable)?;
        self.same_authorization_intent(&current, expected)?;
        if !matches!(current.state, AuthorizationState::Registered) {
            return Ok(Self::authorization_receipt(&current));
        }
        let mut claimed = current;
        claimed.state = AuthorizationState::Delivering {
            claim_id: Uuid::new_v4(),
        };
        match self
            .dependencies
            .state
            .compare_and_swap(key, version, &self.encode_authorization(&claimed)?, None)
            .await
            .map_err(|_| PeerTransportError::Unavailable)?
        {
            CasResult::Ok => {}
            CasResult::Conflict { .. } => {
                let (record, _) = self
                    .load_authorization_versioned(key)
                    .await?
                    .ok_or(PeerTransportError::Unavailable)?;
                self.same_authorization_intent(&record, expected)?;
                return Ok(Self::authorization_receipt(&record));
            }
        }
        let delivery = tokio::time::timeout(
            self.timeout,
            self.adapter
                .resolve_authorization(PeerAuthorizationRequest {
                    endpoint: &claimed.endpoint,
                    transport: &claimed.transport,
                    source_context: &claimed.source_context,
                    task_id: &claimed.task_id,
                    challenge_id: &claimed.challenge_id,
                    progress_cursor: claimed.prior_progress_cursor.as_deref(),
                }),
        )
        .await;
        let state = match delivery {
            Ok(Ok(PeerAuthorizationDisposition::Resolved {
                task,
                progress_cursor,
            })) if Self::valid_authorization_observation(&claimed, &task, &progress_cursor) => {
                AuthorizationState::Resolved {
                    task,
                    progress_cursor,
                }
            }
            Ok(Ok(PeerAuthorizationDisposition::Rejected { code })) if valid_text(&code) => {
                AuthorizationState::Rejected { code }
            }
            _ => AuthorizationState::Uncertain,
        };
        let mut settled = claimed;
        settled.state = state;
        match self
            .dependencies
            .state
            .compare_and_swap(
                key,
                version + 1,
                &self.encode_authorization(&settled)?,
                None,
            )
            .await
            .map_err(|_| PeerTransportError::Unavailable)?
        {
            CasResult::Ok => Ok(Self::authorization_receipt(&settled)),
            CasResult::Conflict { .. } => {
                let (record, _) = self
                    .load_authorization_versioned(key)
                    .await?
                    .ok_or(PeerTransportError::Unavailable)?;
                self.same_authorization_intent(&record, expected)?;
                Ok(Self::authorization_receipt(&record))
            }
        }
    }

    pub(super) async fn reconcile_authorization(
        &self,
        registry: &ApprovedPeerRegistry,
        (agent_id, skill): (&str, &str),
        parent: &VerifiedExecutionContext,
        permits: &[PermitReference],
        (key, expected): (&StateKey, &AuthorizationRecord),
    ) -> Result<PeerAuthorizationReceipt, PeerTransportError> {
        let _ = self
            .refresh_task(
                registry,
                agent_id,
                skill,
                parent,
                permits,
                expected.submission_id,
            )
            .await?;
        let reference = parent
            .reference()
            .map_err(|_| PeerTransportError::Invalid)?;
        let send_key = StateKey::new(
            reference.namespace(),
            reference.tenant(),
            KeyKind::Custom(PEER_SEND_KIND.into()),
            expected.submission_id.to_string(),
        );
        let (send, _) = self
            .load_versioned(&send_key)
            .await?
            .ok_or(PeerTransportError::Conflict)?;
        let SendState::Accepted {
            task,
            progress_cursor: Some(progress_cursor),
            ..
        } = send.state
        else {
            return Ok(Self::authorization_receipt(expected));
        };
        if !Self::valid_authorization_observation(expected, &task, &progress_cursor) {
            return Ok(Self::authorization_receipt(expected));
        }
        for _ in 0..16 {
            let (current, version) = self
                .load_authorization_versioned(key)
                .await?
                .ok_or(PeerTransportError::Unavailable)?;
            self.same_authorization_intent(&current, expected)?;
            if matches!(current.state, AuthorizationState::Resolved { .. }) {
                return Ok(Self::authorization_receipt(&current));
            }
            if !matches!(
                current.state,
                AuthorizationState::Delivering { .. } | AuthorizationState::Uncertain
            ) {
                return Ok(Self::authorization_receipt(&current));
            }
            let mut resolved = current;
            resolved.state = AuthorizationState::Resolved {
                task: task.clone(),
                progress_cursor: progress_cursor.clone(),
            };
            if matches!(
                self.dependencies
                    .state
                    .compare_and_swap(key, version, &self.encode_authorization(&resolved)?, None,)
                    .await
                    .map_err(|_| PeerTransportError::Unavailable)?,
                CasResult::Ok
            ) {
                return Ok(Self::authorization_receipt(&resolved));
            }
        }
        Err(PeerTransportError::Unavailable)
    }

    pub(super) fn valid_authorization_progress(
        record: &AuthorizationRecord,
        observed: &Task,
        cursor: &str,
    ) -> bool {
        valid_progress_cursor(cursor)
            && record.prior_progress_cursor.as_deref() != Some(cursor)
            && valid_task_progress(&record.prior_task, observed)
            && observed.updated_at > record.prior_task.updated_at
            && (observed.status.state != TaskState::AuthRequired
                || observed.pending_approval_id.as_deref() != Some(record.challenge_id.as_str()))
    }

    pub(super) fn valid_authorization_observation(
        record: &AuthorizationRecord,
        observed: &Task,
        cursor: &str,
    ) -> bool {
        Self::valid_authorization_progress(record, observed, cursor)
            && matches!(
                observed.status.state,
                TaskState::Working
                    | TaskState::Completed
                    | TaskState::InputRequired
                    | TaskState::AuthRequired
            )
    }

    pub(super) async fn persist_authorized_task(
        &self,
        key: &StateKey,
        binding: &ApprovedPeerBinding,
        parent: &ExecutionContextReference,
        authorization: &AuthorizationRecord,
        resolved_task: &Task,
        progress_cursor: &str,
    ) -> Result<(), PeerTransportError> {
        for _ in 0..16 {
            let (current, version) = self
                .load_versioned(key)
                .await?
                .ok_or(PeerTransportError::Conflict)?;
            self.authorize_existing(&current, binding, parent, authorization.submission_id)?;
            let SendState::Accepted {
                task,
                source_context,
                progress_cursor: current_cursor,
            } = &current.state
            else {
                return Err(PeerTransportError::Conflict);
            };
            if serde_json::to_value(task).map_err(|_| PeerTransportError::Unavailable)?
                == serde_json::to_value(resolved_task)
                    .map_err(|_| PeerTransportError::Unavailable)?
                && current_cursor.as_deref() == Some(progress_cursor)
            {
                return Ok(());
            }
            if valid_task_progress(resolved_task, task) {
                return Ok(());
            }
            if serde_json::to_value(task).map_err(|_| PeerTransportError::Unavailable)?
                != serde_json::to_value(&authorization.prior_task)
                    .map_err(|_| PeerTransportError::Unavailable)?
                || source_context != &authorization.source_context
                || current_cursor != &authorization.prior_progress_cursor
                || !Self::valid_authorization_observation(
                    authorization,
                    resolved_task,
                    progress_cursor,
                )
            {
                return Err(PeerTransportError::Conflict);
            }
            let mut next = current;
            next.schema = PEER_SEND_SCHEMA;
            next.state = SendState::Accepted {
                task: Box::new(resolved_task.clone()),
                source_context: authorization.source_context.clone(),
                progress_cursor: Some(progress_cursor.into()),
            };
            if matches!(
                self.dependencies
                    .state
                    .compare_and_swap(key, version, &self.encode(&next)?, None)
                    .await
                    .map_err(|_| PeerTransportError::Unavailable)?,
                CasResult::Ok
            ) {
                return Ok(());
            }
        }
        Err(PeerTransportError::Unavailable)
    }
}
