use super::*;

struct ContinuationReplayCheck<'a> {
    binding: &'a ApprovedPeerBinding,
    reference: &'a ExecutionContextReference,
    submission_id: Uuid,
    existing_id: Uuid,
    source_context: &'a ExecutionContextReference,
    current_task_id: &'a str,
    challenge_id: &'a str,
    normalized: &'a TaskMessage,
}

impl DurablePeerTransport {
    /// Respond once to the exact active `InputRequired` challenge recorded for
    /// an accepted peer task. Callers supply message content only: task,
    /// context, and challenge authority are rejected and then injected from the
    /// durable remote snapshot. Intent and a delivery claim precede networking.
    pub async fn continue_task(
        &self,
        registry: &ApprovedPeerRegistry,
        agent_id: &str,
        skill: &str,
        parent: &VerifiedExecutionContext,
        permits: &[PermitReference],
        input: PeerContinuationInput<'_>,
    ) -> Result<PeerContinuationReceipt, PeerTransportError> {
        let response = input.response;
        if response.task_id.is_some()
            || response.context_id.is_some()
            || response.role != TaskRole::User
            || response
                .metadata
                .contains_key(TASK_CHALLENGE_ID_METADATA_KEY)
        {
            return Err(PeerTransportError::Invalid);
        }
        response
            .validate()
            .map_err(|_| PeerTransportError::Invalid)?;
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
        self.continue_authorized(AuthorizedContinuation {
            binding,
            reference,
            send_key,
            send,
            input,
        })
        .await
    }

    pub(super) async fn continue_authorized(
        &self,
        authorized: AuthorizedContinuation<'_>,
    ) -> Result<PeerContinuationReceipt, PeerTransportError> {
        let AuthorizedContinuation {
            binding,
            reference,
            send_key,
            send,
            input,
        } = authorized;
        let submission_id = input.submission_id;
        let response = input.response;
        let SendState::Accepted {
            task: current_task,
            source_context,
            progress_cursor,
        } = &send.state
        else {
            return Err(PeerTransportError::Conflict);
        };
        let (challenge_id, normalized) = Self::normalize_continuation(current_task, response)?;
        let existing_id = continuation_id(submission_id, &challenge_id);
        if current_task.status.state != TaskState::InputRequired {
            return self
                .replay_existing_continuation(&ContinuationReplayCheck {
                    binding,
                    reference: &reference,
                    submission_id,
                    existing_id,
                    source_context,
                    current_task_id: &current_task.id,
                    challenge_id: &challenge_id,
                    normalized: &normalized,
                })
                .await;
        }
        let requested_at_ms = self.dependencies.clock.now().timestamp_millis();
        if requested_at_ms < 0 {
            return Err(PeerTransportError::Invalid);
        }
        let candidate = ContinuationRecord {
            schema: 1,
            submission_id,
            continuation_id: existing_id,
            binding_digest: binding.digest().into(),
            adapter_revision: self.adapter.revision().into(),
            endpoint: binding.endpoint().into(),
            transport: binding.transport().into(),
            source_context: source_context.clone(),
            task_id: current_task.id.clone(),
            challenge_id,
            prior_task: current_task.clone(),
            prior_progress_cursor: progress_cursor.clone(),
            message_digest: message_digest(&normalized)?,
            message: normalized,
            requested_at_ms,
            state: ContinuationState::Registered,
        };
        let key = Self::continuation_key(&reference, candidate.continuation_id);
        let created = self
            .dependencies
            .state
            .check_and_set(&key, &self.encode_continuation(&candidate)?, None)
            .await
            .map_err(|_| PeerTransportError::Unavailable)?;
        let receipt = if created {
            self.claim_and_continue(&key, &candidate).await?
        } else {
            let (record, _) = self
                .load_continuation_versioned(&key)
                .await?
                .ok_or(PeerTransportError::Unavailable)?;
            self.same_continuation_intent(&record, &candidate)?;
            if matches!(record.state, ContinuationState::Registered) {
                self.claim_and_continue(&key, &record).await?
            } else {
                Self::continuation_receipt(&record)
            }
        };
        if let PeerContinuationStatus::Accepted {
            task,
            progress_cursor,
        } = &receipt.status
        {
            self.persist_continued_task(ContinuedTaskProjection {
                key: &send_key,
                binding,
                parent: &reference,
                continuation: &candidate,
                continued_task: task,
                progress_cursor,
            })
            .await?;
        }
        Ok(receipt)
    }

    async fn replay_existing_continuation(
        &self,
        check: &ContinuationReplayCheck<'_>,
    ) -> Result<PeerContinuationReceipt, PeerTransportError> {
        let ContinuationReplayCheck {
            binding,
            reference,
            submission_id,
            existing_id,
            source_context,
            current_task_id,
            challenge_id,
            normalized,
        } = *check;
        let key = Self::continuation_key(reference, existing_id);
        let (record, _) = self
            .load_continuation_versioned(&key)
            .await?
            .ok_or(PeerTransportError::Conflict)?;
        if !self.valid_continuation_record(&record)
            || record.submission_id != submission_id
            || record.continuation_id != existing_id
            || record.binding_digest != binding.digest()
            || record.endpoint != binding.endpoint()
            || record.transport != binding.transport()
            || record.source_context != *source_context
            || record.task_id != current_task_id
            || record.challenge_id != challenge_id
            || record.message_digest != message_digest(normalized)?
            || serde_json::to_value(&record.message).map_err(|_| PeerTransportError::Conflict)?
                != serde_json::to_value(normalized).map_err(|_| PeerTransportError::Conflict)?
        {
            return Err(PeerTransportError::Conflict);
        }
        Ok(Self::continuation_receipt(&record))
    }

    pub(super) fn normalize_continuation(
        task: &Task,
        response: &TaskMessage,
    ) -> Result<(String, TaskMessage), PeerTransportError> {
        let challenge_id = if task.status.state == TaskState::InputRequired {
            task.pending_approval_id
                .clone()
                .filter(|id| valid_text(id))
                .ok_or(PeerTransportError::Conflict)?
        } else {
            task.history
                .iter()
                .find(|message| message.message_id == response.message_id)
                .and_then(|message| {
                    message
                        .metadata
                        .get(TASK_CHALLENGE_ID_METADATA_KEY)
                        .and_then(serde_json::Value::as_str)
                })
                .filter(|id| valid_text(id))
                .map(str::to_owned)
                .ok_or(PeerTransportError::Conflict)?
        };
        let mut normalized = response.clone();
        normalized.task_id = Some(task.id.clone());
        normalized.context_id.clone_from(&task.context_id);
        normalized.metadata.insert(
            TASK_CHALLENGE_ID_METADATA_KEY.into(),
            serde_json::Value::String(challenge_id.clone()),
        );
        normalized
            .validate_in_task(&task.id)
            .map_err(|_| PeerTransportError::Invalid)?;
        if task.status.state != TaskState::InputRequired {
            let applied = task
                .history
                .iter()
                .find(|message| message.message_id == normalized.message_id)
                .ok_or(PeerTransportError::Conflict)?;
            if serde_json::to_value(applied).map_err(|_| PeerTransportError::Conflict)?
                != serde_json::to_value(&normalized).map_err(|_| PeerTransportError::Conflict)?
            {
                return Err(PeerTransportError::Conflict);
            }
        }
        Ok((challenge_id, normalized))
    }

    pub(super) fn apply_task_observation(
        record: &SendRecord,
        observed: PeerTaskObservation,
    ) -> Result<Option<SendRecord>, PeerTransportError> {
        let SendState::Accepted {
            task: current,
            source_context,
            progress_cursor,
        } = &record.state
        else {
            return Err(PeerTransportError::Conflict);
        };
        let (observed, observed_cursor) = match observed {
            PeerTaskObservation::Unchanged {
                progress_cursor: observed_cursor,
            } => {
                if progress_cursor.as_deref() != Some(observed_cursor.as_str())
                    || !valid_progress_cursor(&observed_cursor)
                {
                    return Err(PeerTransportError::Unavailable);
                }
                return Ok(None);
            }
            PeerTaskObservation::Updated {
                task,
                progress_cursor,
            } => (task, progress_cursor),
        };
        if observed_cursor
            .as_deref()
            .is_some_and(|cursor| !valid_progress_cursor(cursor))
            || (progress_cursor.is_some() && observed_cursor.is_none())
            || !valid_task_progress(current, &observed)
        {
            return Err(PeerTransportError::Unavailable);
        }
        let task_unchanged = serde_json::to_value(current)
            .map_err(|_| PeerTransportError::Unavailable)?
            == serde_json::to_value(&observed).map_err(|_| PeerTransportError::Unavailable)?;
        if progress_cursor == &observed_cursor {
            return if task_unchanged {
                Ok(None)
            } else {
                Err(PeerTransportError::Unavailable)
            };
        }
        let mut refreshed = record.clone();
        refreshed.schema = PEER_SEND_SCHEMA;
        refreshed.state = SendState::Accepted {
            task: observed,
            source_context: source_context.clone(),
            progress_cursor: observed_cursor,
        };
        Ok(Some(refreshed))
    }

    pub(super) async fn claim_and_continue(
        &self,
        key: &StateKey,
        expected: &ContinuationRecord,
    ) -> Result<PeerContinuationReceipt, PeerTransportError> {
        let (current, version) = self
            .load_continuation_versioned(key)
            .await?
            .ok_or(PeerTransportError::Unavailable)?;
        self.same_continuation_intent(&current, expected)?;
        if !matches!(current.state, ContinuationState::Registered) {
            return Ok(Self::continuation_receipt(&current));
        }
        let mut claimed = current.clone();
        claimed.state = ContinuationState::Delivering {
            claim_id: Uuid::new_v4(),
        };
        match self
            .dependencies
            .state
            .compare_and_swap(key, version, &self.encode_continuation(&claimed)?, None)
            .await
            .map_err(|_| PeerTransportError::Unavailable)?
        {
            CasResult::Ok => {}
            CasResult::Conflict { .. } => {
                let (record, _) = self
                    .load_continuation_versioned(key)
                    .await?
                    .ok_or(PeerTransportError::Unavailable)?;
                self.same_continuation_intent(&record, expected)?;
                return Ok(Self::continuation_receipt(&record));
            }
        }
        let delivery = tokio::time::timeout(
            self.timeout,
            self.adapter.continue_task(PeerContinuationRequest {
                endpoint: &claimed.endpoint,
                transport: &claimed.transport,
                source_context: &claimed.source_context,
                task_id: &claimed.task_id,
                challenge_id: &claimed.challenge_id,
                progress_cursor: claimed.prior_progress_cursor.as_deref(),
                message: &claimed.message,
            }),
        )
        .await;
        let state = match delivery {
            Ok(Ok(PeerContinuationDisposition::Accepted {
                task,
                progress_cursor,
            })) if Self::valid_continuation_result(
                &claimed,
                &claimed.prior_task,
                &task,
                &progress_cursor,
            ) =>
            {
                ContinuationState::Accepted {
                    task,
                    progress_cursor,
                }
            }
            Ok(Ok(PeerContinuationDisposition::Rejected { code })) if valid_text(&code) => {
                ContinuationState::Rejected { code }
            }
            _ => ContinuationState::Uncertain,
        };
        let mut settled = claimed;
        settled.state = state;
        let encoded = self
            .encode_continuation(&settled)
            .map_err(|_| PeerTransportError::Unavailable)?;
        match self
            .dependencies
            .state
            .compare_and_swap(key, version + 1, &encoded, None)
            .await
            .map_err(|_| PeerTransportError::Unavailable)?
        {
            CasResult::Ok => Ok(Self::continuation_receipt(&settled)),
            CasResult::Conflict { .. } => {
                let (record, _) = self
                    .load_continuation_versioned(key)
                    .await?
                    .ok_or(PeerTransportError::Unavailable)?;
                self.same_continuation_intent(&record, expected)?;
                Ok(Self::continuation_receipt(&record))
            }
        }
    }

    pub(super) fn valid_continuation_result(
        record: &ContinuationRecord,
        prior: &Task,
        observed: &Task,
        cursor: &str,
    ) -> bool {
        valid_progress_cursor(cursor)
            && record.prior_progress_cursor.as_deref() != Some(cursor)
            && valid_task_progress(prior, observed)
            && observed.updated_at > prior.updated_at
            && observed.history.iter().any(|message| {
                message.message_id == record.message.message_id
                    && serde_json::to_value(message).ok()
                        == serde_json::to_value(&record.message).ok()
            })
            && (observed.status.state != TaskState::InputRequired
                || observed.pending_approval_id.as_deref() != Some(record.challenge_id.as_str()))
    }

    pub(super) async fn persist_continued_task(
        &self,
        projection: ContinuedTaskProjection<'_>,
    ) -> Result<(), PeerTransportError> {
        let ContinuedTaskProjection {
            key,
            binding,
            parent,
            continuation,
            continued_task,
            progress_cursor,
        } = projection;
        for _ in 0..16 {
            let (current, version) = self
                .load_versioned(key)
                .await?
                .ok_or(PeerTransportError::Conflict)?;
            self.authorize_existing(&current, binding, parent, continuation.submission_id)?;
            let SendState::Accepted {
                task,
                source_context,
                progress_cursor: current_cursor,
            } = &current.state
            else {
                return Err(PeerTransportError::Conflict);
            };
            if serde_json::to_value(task).map_err(|_| PeerTransportError::Unavailable)?
                == serde_json::to_value(continued_task)
                    .map_err(|_| PeerTransportError::Unavailable)?
                && current_cursor.as_deref() == Some(progress_cursor)
            {
                return Ok(());
            }
            if valid_task_progress(continued_task, task) {
                return if task.history.iter().any(|message| {
                    message.message_id == continuation.message.message_id
                        && serde_json::to_value(message).ok()
                            == serde_json::to_value(&continuation.message).ok()
                }) {
                    Ok(())
                } else {
                    Err(PeerTransportError::Conflict)
                };
            }
            if serde_json::to_value(task).map_err(|_| PeerTransportError::Unavailable)?
                != serde_json::to_value(&continuation.prior_task)
                    .map_err(|_| PeerTransportError::Unavailable)?
                || source_context != &continuation.source_context
                || current_cursor != &continuation.prior_progress_cursor
                || !Self::valid_continuation_result(
                    continuation,
                    &continuation.prior_task,
                    continued_task,
                    progress_cursor,
                )
            {
                return Err(PeerTransportError::Conflict);
            }
            let mut next = current;
            next.schema = PEER_SEND_SCHEMA;
            next.state = SendState::Accepted {
                task: Box::new(continued_task.clone()),
                source_context: continuation.source_context.clone(),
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
