use super::*;

impl DurablePeerTransport {
    pub(super) fn same_intent(
        &self,
        actual: &SendRecord,
        expected: &SendRecord,
    ) -> Result<(), PeerTransportError> {
        if !self.valid_record(actual) || !self.valid_record(expected) {
            return Err(PeerTransportError::Conflict);
        }
        let mut actual = actual.clone();
        let mut expected = expected.clone();
        actual.schema = PEER_SEND_SCHEMA;
        expected.schema = PEER_SEND_SCHEMA;
        actual.state = SendState::Registered;
        expected.state = SendState::Registered;
        actual.created_at_ms = 0;
        expected.created_at_ms = 0;
        let actual_value =
            serde_json::to_value(&actual).map_err(|_| PeerTransportError::Conflict)?;
        let expected_value =
            serde_json::to_value(&expected).map_err(|_| PeerTransportError::Conflict)?;
        if actual_value != expected_value {
            return Err(PeerTransportError::Conflict);
        }
        Ok(())
    }

    pub(super) fn authorize_existing(
        &self,
        record: &SendRecord,
        binding: &ApprovedPeerBinding,
        parent: &ExecutionContextReference,
        submission_id: Uuid,
    ) -> Result<(), PeerTransportError> {
        if !self.valid_record(record)
            || record.submission_id != submission_id
            || &record.parent != parent
            || record.binding_digest != binding.digest()
            || record.endpoint != binding.endpoint()
            || record.transport != binding.transport()
        {
            return Err(PeerTransportError::Conflict);
        }
        Ok(())
    }

    pub(super) fn same_cancel_intent(
        &self,
        actual: &CancelRecord,
        expected: &CancelRecord,
    ) -> Result<(), PeerTransportError> {
        if !self.valid_cancel_record(actual)
            || !self.valid_cancel_record(expected)
            || actual.schema != expected.schema
            || actual.submission_id != expected.submission_id
            || actual.cancellation_id != expected.cancellation_id
            || actual.binding_digest != expected.binding_digest
            || actual.adapter_revision != expected.adapter_revision
            || actual.endpoint != expected.endpoint
            || actual.transport != expected.transport
            || actual.source_context != expected.source_context
            || actual.task_id != expected.task_id
        {
            return Err(PeerTransportError::Conflict);
        }
        Ok(())
    }

    pub(super) fn same_continuation_intent(
        &self,
        actual: &ContinuationRecord,
        expected: &ContinuationRecord,
    ) -> Result<(), PeerTransportError> {
        if !self.valid_continuation_record(actual)
            || !self.valid_continuation_record(expected)
            || actual.schema != expected.schema
            || actual.submission_id != expected.submission_id
            || actual.continuation_id != expected.continuation_id
            || actual.binding_digest != expected.binding_digest
            || actual.adapter_revision != expected.adapter_revision
            || actual.endpoint != expected.endpoint
            || actual.transport != expected.transport
            || actual.source_context != expected.source_context
            || actual.task_id != expected.task_id
            || actual.challenge_id != expected.challenge_id
            || serde_json::to_value(&actual.prior_task).map_err(|_| PeerTransportError::Conflict)?
                != serde_json::to_value(&expected.prior_task)
                    .map_err(|_| PeerTransportError::Conflict)?
            || actual.prior_progress_cursor != expected.prior_progress_cursor
            || actual.message_digest != expected.message_digest
            || serde_json::to_value(&actual.message).map_err(|_| PeerTransportError::Conflict)?
                != serde_json::to_value(&expected.message)
                    .map_err(|_| PeerTransportError::Conflict)?
        {
            return Err(PeerTransportError::Conflict);
        }
        Ok(())
    }

    pub(super) fn authorize_existing_authorization(
        &self,
        record: &AuthorizationRecord,
        binding: &ApprovedPeerBinding,
        source_context: &ExecutionContextReference,
        task_id: &str,
        input: &PeerAuthorizationInput<'_>,
    ) -> Result<(), PeerTransportError> {
        if !self.valid_authorization_record(record)
            || record.submission_id != input.submission_id
            || record.authorization_id != authorization_id(input.submission_id, input.challenge_id)
            || record.binding_digest != binding.digest()
            || record.endpoint != binding.endpoint()
            || record.transport != binding.transport()
            || &record.source_context != source_context
            || record.task_id != task_id
            || record.challenge_id != input.challenge_id
        {
            return Err(PeerTransportError::Conflict);
        }
        Ok(())
    }

    pub(super) fn same_authorization_intent(
        &self,
        actual: &AuthorizationRecord,
        expected: &AuthorizationRecord,
    ) -> Result<(), PeerTransportError> {
        if !self.valid_authorization_record(actual)
            || !self.valid_authorization_record(expected)
            || actual.schema != expected.schema
            || actual.submission_id != expected.submission_id
            || actual.authorization_id != expected.authorization_id
            || actual.binding_digest != expected.binding_digest
            || actual.adapter_revision != expected.adapter_revision
            || actual.endpoint != expected.endpoint
            || actual.transport != expected.transport
            || actual.source_context != expected.source_context
            || actual.task_id != expected.task_id
            || actual.challenge_id != expected.challenge_id
            || serde_json::to_value(&actual.prior_task).map_err(|_| PeerTransportError::Conflict)?
                != serde_json::to_value(&expected.prior_task)
                    .map_err(|_| PeerTransportError::Conflict)?
            || actual.prior_progress_cursor != expected.prior_progress_cursor
        {
            return Err(PeerTransportError::Conflict);
        }
        Ok(())
    }

    pub(super) fn valid_authorization_record(&self, record: &AuthorizationRecord) -> bool {
        let state_valid = match &record.state {
            AuthorizationState::Rejected { code } => valid_text(code),
            AuthorizationState::Resolved {
                task,
                progress_cursor,
            } => Self::valid_authorization_observation(record, task, progress_cursor),
            AuthorizationState::Registered
            | AuthorizationState::Delivering { .. }
            | AuthorizationState::Uncertain => true,
        };
        record.schema == 1
            && record.authorization_id
                == authorization_id(record.submission_id, &record.challenge_id)
            && record.binding_digest == self.adapter.binding_digest()
            && record.adapter_revision == self.adapter.revision()
            && valid_digest(&record.binding_digest)
            && valid_text(&record.adapter_revision)
            && valid_endpoint(&record.endpoint)
            && matches!(record.transport.as_str(), "rest" | "json-rpc")
            && valid_text(&record.task_id)
            && valid_text(&record.challenge_id)
            && record.prior_task.validate().is_ok()
            && record.prior_task.id == record.task_id
            && record.prior_task.namespace == record.source_context.namespace()
            && record.prior_task.tenant == record.source_context.tenant()
            && record.prior_task.status.state == TaskState::AuthRequired
            && record.prior_task.pending_approval_id.as_deref()
                == Some(record.challenge_id.as_str())
            && record
                .prior_progress_cursor
                .as_deref()
                .is_none_or(valid_progress_cursor)
            && record.requested_at_ms >= 0
            && state_valid
    }

    pub(super) fn authorization_receipt(record: &AuthorizationRecord) -> PeerAuthorizationReceipt {
        let status = match &record.state {
            AuthorizationState::Rejected { code } => {
                PeerAuthorizationStatus::Rejected { code: code.clone() }
            }
            AuthorizationState::Resolved {
                task,
                progress_cursor,
            } => PeerAuthorizationStatus::Resolved {
                task: task.clone(),
                progress_cursor: progress_cursor.clone(),
            },
            AuthorizationState::Registered
            | AuthorizationState::Delivering { .. }
            | AuthorizationState::Uncertain => PeerAuthorizationStatus::Uncertain,
        };
        PeerAuthorizationReceipt {
            submission_id: record.submission_id,
            authorization_id: record.authorization_id,
            status,
        }
    }

    pub(super) fn valid_continuation_record(&self, record: &ContinuationRecord) -> bool {
        let state_valid = match &record.state {
            ContinuationState::Rejected { code } => valid_text(code),
            ContinuationState::Accepted {
                task,
                progress_cursor,
            } => {
                task.validate().is_ok()
                    && task.id == record.task_id
                    && task.namespace == record.source_context.namespace()
                    && task.tenant == record.source_context.tenant()
                    && valid_progress_cursor(progress_cursor)
                    && record.prior_progress_cursor.as_deref() != Some(progress_cursor)
                    && task.history.iter().any(|message| {
                        message.message_id == record.message.message_id
                            && serde_json::to_value(message).ok()
                                == serde_json::to_value(&record.message).ok()
                    })
            }
            ContinuationState::Registered
            | ContinuationState::Delivering { .. }
            | ContinuationState::Uncertain => true,
        };
        record.schema == 1
            && record.continuation_id == continuation_id(record.submission_id, &record.challenge_id)
            && record.binding_digest == self.adapter.binding_digest()
            && record.adapter_revision == self.adapter.revision()
            && valid_digest(&record.binding_digest)
            && valid_text(&record.adapter_revision)
            && valid_endpoint(&record.endpoint)
            && matches!(record.transport.as_str(), "rest" | "json-rpc")
            && valid_text(&record.task_id)
            && valid_text(&record.challenge_id)
            && record.prior_task.validate().is_ok()
            && record.prior_task.id == record.task_id
            && record.prior_task.namespace == record.source_context.namespace()
            && record.prior_task.tenant == record.source_context.tenant()
            && record.prior_task.status.state == TaskState::InputRequired
            && record.prior_task.pending_approval_id.as_deref()
                == Some(record.challenge_id.as_str())
            && record
                .prior_progress_cursor
                .as_deref()
                .is_none_or(valid_progress_cursor)
            && record.message.validate_in_task(&record.task_id).is_ok()
            && record.message.role == TaskRole::User
            && record.message.task_id.as_deref() == Some(record.task_id.as_str())
            && record
                .message
                .metadata
                .get(TASK_CHALLENGE_ID_METADATA_KEY)
                .and_then(serde_json::Value::as_str)
                == Some(record.challenge_id.as_str())
            && valid_digest(&record.message_digest)
            && message_digest(&record.message).is_ok_and(|digest| digest == record.message_digest)
            && record.requested_at_ms >= 0
            && match &record.state {
                ContinuationState::Accepted {
                    task,
                    progress_cursor,
                } => Self::valid_continuation_result(
                    record,
                    &record.prior_task,
                    task,
                    progress_cursor,
                ),
                _ => true,
            }
            && state_valid
    }

    pub(super) fn continuation_receipt(record: &ContinuationRecord) -> PeerContinuationReceipt {
        let status = match &record.state {
            ContinuationState::Rejected { code } => {
                PeerContinuationStatus::Rejected { code: code.clone() }
            }
            ContinuationState::Accepted {
                task,
                progress_cursor,
            } => PeerContinuationStatus::Accepted {
                task: task.clone(),
                progress_cursor: progress_cursor.clone(),
            },
            ContinuationState::Registered
            | ContinuationState::Delivering { .. }
            | ContinuationState::Uncertain => PeerContinuationStatus::Uncertain,
        };
        PeerContinuationReceipt {
            submission_id: record.submission_id,
            continuation_id: record.continuation_id,
            status,
        }
    }

    pub(super) fn valid_cancel_record(&self, record: &CancelRecord) -> bool {
        let state_valid = match &record.state {
            CancelState::Rejected { code } => valid_text(code),
            CancelState::Restricted { task } => {
                task.validate().is_ok()
                    && !task.status.state.is_terminal()
                    && task.id == record.task_id
                    && task.namespace == record.source_context.namespace()
                    && task.tenant == record.source_context.tenant()
            }
            CancelState::Reconciled { task } => {
                task.validate().is_ok()
                    && task.status.state.is_terminal()
                    && task.id == record.task_id
                    && task.namespace == record.source_context.namespace()
                    && task.tenant == record.source_context.tenant()
            }
            CancelState::Registered
            | CancelState::Delivering { .. }
            | CancelState::Unsupported
            | CancelState::Uncertain => true,
        };
        record.schema == 1
            && record.cancellation_id == cancellation_id(record.submission_id)
            && record.binding_digest == self.adapter.binding_digest()
            && record.adapter_revision == self.adapter.revision()
            && valid_digest(&record.binding_digest)
            && valid_text(&record.adapter_revision)
            && valid_endpoint(&record.endpoint)
            && matches!(record.transport.as_str(), "rest" | "json-rpc")
            && valid_text(&record.task_id)
            && record.requested_at_ms >= 0
            && state_valid
    }

    pub(super) fn cancel_receipt(record: &CancelRecord) -> PeerCancelReceipt {
        let status = match &record.state {
            CancelState::Unsupported => PeerCancelStatus::Unsupported,
            CancelState::Rejected { code } => PeerCancelStatus::Rejected { code: code.clone() },
            CancelState::Restricted { task } => PeerCancelStatus::Restricted { task: task.clone() },
            CancelState::Reconciled { task } => PeerCancelStatus::Reconciled { task: task.clone() },
            CancelState::Registered | CancelState::Delivering { .. } | CancelState::Uncertain => {
                PeerCancelStatus::Uncertain
            }
        };
        PeerCancelReceipt {
            submission_id: record.submission_id,
            cancellation_id: record.cancellation_id,
            status,
        }
    }

    pub(super) fn valid_record(&self, record: &SendRecord) -> bool {
        let state_valid = match &record.state {
            SendState::Registered | SendState::Delivering { .. } | SendState::Uncertain => true,
            SendState::Accepted {
                task,
                source_context,
                progress_cursor,
            } => {
                task.validate().is_ok()
                    && task.namespace == record.parent.namespace()
                    && task.tenant == record.parent.tenant()
                    && source_context == &record.parent
                    && progress_cursor.as_deref().is_none_or(valid_progress_cursor)
            }
            SendState::Rejected { code } => valid_text(code),
        };
        matches!(record.schema, 1 | PEER_SEND_SCHEMA)
            && (record.schema != 1
                || !matches!(
                    &record.state,
                    SendState::Accepted {
                        progress_cursor: Some(_),
                        ..
                    }
                ))
            && record.binding_digest == self.adapter.binding_digest()
            && record.adapter_revision == self.adapter.revision()
            && record.capability == self.adapter.submission_capability()
            && valid_digest(&record.binding_digest)
            && valid_text(&record.adapter_revision)
            && valid_endpoint(&record.endpoint)
            && matches!(record.transport.as_str(), "rest" | "json-rpc")
            && valid_digest(&record.message_digest)
            && record.message.validate().is_ok()
            && record.message.task_id.is_none()
            && acteon_governance::permit::permit_revision_tag(&record.permits).is_ok()
            && record.submission_id
                == submission_id(&record.parent, &record.binding_digest, &record.message)
            && message_digest(&record.message).is_ok_and(|d| d == record.message_digest)
            && record.created_at_ms >= 0
            && state_valid
    }

    pub(super) fn receipt(record: &SendRecord) -> PeerSendReceipt {
        let status = match &record.state {
            SendState::Accepted {
                task,
                source_context,
                ..
            } => PeerSendStatus::Accepted {
                task: task.clone(),
                source_context: source_context.clone(),
            },
            SendState::Rejected { code } => PeerSendStatus::Rejected { code: code.clone() },
            SendState::Registered | SendState::Delivering { .. } | SendState::Uncertain => {
                PeerSendStatus::Uncertain
            }
        };
        PeerSendReceipt {
            submission_id: record.submission_id,
            status,
        }
    }

    pub(super) fn encode(&self, record: &SendRecord) -> Result<String, PeerTransportError> {
        let raw = serde_json::to_string(record).map_err(|_| PeerTransportError::Invalid)?;
        if raw.len() > MAX_RECORD_BYTES {
            return Err(PeerTransportError::Invalid);
        }
        self.dependencies
            .encryptor
            .as_ref()
            .map_or(Ok(raw.clone()), |encryptor| {
                encryptor
                    .encrypt_str(&raw)
                    .map_err(|_| PeerTransportError::Unavailable)
            })
    }

    pub(super) fn encode_cancel(
        &self,
        record: &CancelRecord,
    ) -> Result<String, PeerTransportError> {
        let raw = serde_json::to_string(record).map_err(|_| PeerTransportError::Invalid)?;
        if raw.len() > MAX_RECORD_BYTES {
            return Err(PeerTransportError::Invalid);
        }
        self.dependencies
            .encryptor
            .as_ref()
            .map_or(Ok(raw.clone()), |encryptor| {
                encryptor
                    .encrypt_str(&raw)
                    .map_err(|_| PeerTransportError::Unavailable)
            })
    }

    pub(super) fn encode_continuation(
        &self,
        record: &ContinuationRecord,
    ) -> Result<String, PeerTransportError> {
        let raw = serde_json::to_string(record).map_err(|_| PeerTransportError::Invalid)?;
        if raw.len() > MAX_RECORD_BYTES {
            return Err(PeerTransportError::Invalid);
        }
        self.dependencies
            .encryptor
            .as_ref()
            .map_or(Ok(raw.clone()), |encryptor| {
                encryptor
                    .encrypt_str(&raw)
                    .map_err(|_| PeerTransportError::Unavailable)
            })
    }

    pub(super) fn encode_authorization(
        &self,
        record: &AuthorizationRecord,
    ) -> Result<String, PeerTransportError> {
        let raw = serde_json::to_string(record).map_err(|_| PeerTransportError::Invalid)?;
        if raw.len() > MAX_RECORD_BYTES {
            return Err(PeerTransportError::Invalid);
        }
        self.dependencies
            .encryptor
            .as_ref()
            .map_or(Ok(raw.clone()), |encryptor| {
                encryptor
                    .encrypt_str(&raw)
                    .map_err(|_| PeerTransportError::Unavailable)
            })
    }

    pub(super) fn decode(&self, raw: &str) -> Result<SendRecord, PeerTransportError> {
        if raw.len() > MAX_RECORD_BYTES * 2 {
            return Err(PeerTransportError::Conflict);
        }
        let decoded = self.dependencies.encryptor.as_ref().map_or_else(
            || Ok(raw.to_owned()),
            |encryptor| {
                encryptor
                    .decrypt_str(raw)
                    .map_err(|_| PeerTransportError::Unavailable)
            },
        )?;
        if decoded.len() > MAX_RECORD_BYTES {
            return Err(PeerTransportError::Conflict);
        }
        serde_json::from_str(&decoded).map_err(|_| PeerTransportError::Conflict)
    }

    pub(super) fn decode_cancel(&self, raw: &str) -> Result<CancelRecord, PeerTransportError> {
        if raw.len() > MAX_RECORD_BYTES * 2 {
            return Err(PeerTransportError::Conflict);
        }
        let decoded = self.dependencies.encryptor.as_ref().map_or_else(
            || Ok(raw.to_owned()),
            |encryptor| {
                encryptor
                    .decrypt_str(raw)
                    .map_err(|_| PeerTransportError::Unavailable)
            },
        )?;
        if decoded.len() > MAX_RECORD_BYTES {
            return Err(PeerTransportError::Conflict);
        }
        serde_json::from_str(&decoded).map_err(|_| PeerTransportError::Conflict)
    }

    pub(super) fn decode_continuation(
        &self,
        raw: &str,
    ) -> Result<ContinuationRecord, PeerTransportError> {
        if raw.len() > MAX_RECORD_BYTES * 2 {
            return Err(PeerTransportError::Conflict);
        }
        let decoded = self.dependencies.encryptor.as_ref().map_or_else(
            || Ok(raw.to_owned()),
            |encryptor| {
                encryptor
                    .decrypt_str(raw)
                    .map_err(|_| PeerTransportError::Unavailable)
            },
        )?;
        if decoded.len() > MAX_RECORD_BYTES {
            return Err(PeerTransportError::Conflict);
        }
        serde_json::from_str(&decoded).map_err(|_| PeerTransportError::Conflict)
    }

    pub(super) fn decode_authorization(
        &self,
        raw: &str,
    ) -> Result<AuthorizationRecord, PeerTransportError> {
        if raw.len() > MAX_RECORD_BYTES * 2 {
            return Err(PeerTransportError::Conflict);
        }
        let decoded = self.dependencies.encryptor.as_ref().map_or_else(
            || Ok(raw.to_owned()),
            |encryptor| {
                encryptor
                    .decrypt_str(raw)
                    .map_err(|_| PeerTransportError::Unavailable)
            },
        )?;
        if decoded.len() > MAX_RECORD_BYTES {
            return Err(PeerTransportError::Conflict);
        }
        serde_json::from_str(&decoded).map_err(|_| PeerTransportError::Conflict)
    }

    pub(super) async fn load_versioned(
        &self,
        key: &StateKey,
    ) -> Result<Option<(SendRecord, u64)>, PeerTransportError> {
        self.dependencies
            .state
            .get_versioned(key)
            .await
            .map_err(|_| PeerTransportError::Unavailable)?
            .map(|(raw, version)| self.decode(&raw).map(|record| (record, version)))
            .transpose()
    }

    pub(super) async fn load_cancel_versioned(
        &self,
        key: &StateKey,
    ) -> Result<Option<(CancelRecord, u64)>, PeerTransportError> {
        self.dependencies
            .state
            .get_versioned(key)
            .await
            .map_err(|_| PeerTransportError::Unavailable)?
            .map(|(raw, version)| self.decode_cancel(&raw).map(|record| (record, version)))
            .transpose()
    }

    pub(super) async fn load_continuation_versioned(
        &self,
        key: &StateKey,
    ) -> Result<Option<(ContinuationRecord, u64)>, PeerTransportError> {
        self.dependencies
            .state
            .get_versioned(key)
            .await
            .map_err(|_| PeerTransportError::Unavailable)?
            .map(|(raw, version)| {
                self.decode_continuation(&raw)
                    .map(|record| (record, version))
            })
            .transpose()
    }

    pub(super) async fn load_authorization_versioned(
        &self,
        key: &StateKey,
    ) -> Result<Option<(AuthorizationRecord, u64)>, PeerTransportError> {
        self.dependencies
            .state
            .get_versioned(key)
            .await
            .map_err(|_| PeerTransportError::Unavailable)?
            .map(|(raw, version)| {
                self.decode_authorization(&raw)
                    .map(|record| (record, version))
            })
            .transpose()
    }
}

pub(super) fn state_can_reach(current: TaskState, observed: TaskState) -> bool {
    use TaskState::{
        AuthRequired, Canceled, Completed, Failed, InputRequired, Rejected, Submitted, Working,
    };
    current == observed
        || match current {
            Submitted => matches!(
                observed,
                Working | Completed | Failed | Canceled | InputRequired | AuthRequired | Rejected
            ),
            Working => matches!(
                observed,
                Completed | Failed | Canceled | InputRequired | AuthRequired
            ),
            InputRequired | AuthRequired => {
                matches!(
                    observed,
                    Working | Completed | Failed | Canceled | InputRequired | AuthRequired
                )
            }
            Completed | Failed | Canceled | Rejected => false,
        }
}

pub(super) fn valid_task_progress(current: &Task, observed: &Task) -> bool {
    observed.validate().is_ok()
        && observed.id == current.id
        && observed.namespace == current.namespace
        && observed.tenant == current.tenant
        && observed.context_id == current.context_id
        && observed.created_at == current.created_at
        && observed.working_ttl_ms == current.working_ttl_ms
        && observed.updated_at >= current.updated_at
        && observed.status.timestamp >= current.status.timestamp
        && state_can_reach(current.status.state, observed.status.state)
        && (observed.updated_at != current.updated_at
            || serde_json::to_value(observed).ok() == serde_json::to_value(current).ok())
}
