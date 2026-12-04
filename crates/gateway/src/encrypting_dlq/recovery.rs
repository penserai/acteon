use super::EncryptingDeadLetterSink;
use acteon_executor::dlq::recovery::DeadLetterStatus;
use acteon_executor::dlq::recovery::{
    DeadLetterCommand, DeadLetterRecord, DeadLetterRecoveryError, DeadLetterTransition,
};
use acteon_executor::{DeadLetterEntry, DeadLetterError, DeadLetterSelection};
use serde_json::Value;

impl EncryptingDeadLetterSink {
    pub(super) fn decode_value(&self, value: &Value) -> Result<Value, DeadLetterError> {
        if let Value::String(ciphertext) = value
            && acteon_crypto::is_encrypted(ciphertext)
        {
            self.encryptor
                .decrypt(ciphertext)
                .map_err(|_| self.failure("decryption"))
        } else {
            Ok(value.clone())
        }
    }

    fn encode_value(&self, value: &Value) -> Result<Value, DeadLetterError> {
        self.encryptor
            .encrypt(value)
            .map(Value::String)
            .map_err(|_| self.failure("encryption"))
    }

    pub(super) fn decode_record(&self, mut record: DeadLetterRecord) -> DeadLetterRecord {
        if let Ok(payload) = self.decode_value(&record.entry.action.payload) {
            record.entry.action.payload = payload;
        } else {
            record.entry.action.payload = Value::Null;
            record.payload_unavailable = true;
        }
        self.decode_receipt(record)
    }

    fn decode_receipt(&self, mut record: DeadLetterRecord) -> DeadLetterRecord {
        if let Some(value) = &record.replay_outcome {
            if let Ok(outcome) = self.decode_value(value) {
                record.replay_outcome = Some(outcome);
            } else {
                record.replay_outcome = None;
                record.receipt_unavailable = true;
            }
        }
        record
    }

    pub(super) async fn recover_transition(
        &self,
        selection: &DeadLetterSelection,
        id: &str,
        command: &DeadLetterCommand,
    ) -> Result<DeadLetterTransition, DeadLetterRecoveryError> {
        match command {
            DeadLetterCommand::StartReplay { .. } => {
                // Decrypt while the original is retained, before publishing the
                // replay intent. Reuse these bytes after commit instead of a
                // second decryption that could fail after claiming execution.
                let before = self
                    .inner
                    .inspect(selection, id)
                    .await?
                    .ok_or(DeadLetterRecoveryError::NotFound)?;
                let payload = self
                    .decode_value(&before.entry.action.payload)
                    .map_err(|_| {
                        DeadLetterRecoveryError::Storage(
                            "payload decryption unavailable; original retained".into(),
                        )
                    })?;
                let mut result = self.inner.transition(selection, id, command).await?;
                if serde_json::to_value(&before.entry)?
                    != serde_json::to_value(&result.record.entry)?
                {
                    return Err(DeadLetterRecoveryError::Conflict(
                        "failure identity changed during replay admission".into(),
                    ));
                }
                result.record.entry.action.payload = payload;
                result.record = self.decode_receipt(result.record);
                Ok(result)
            }
            DeadLetterCommand::CompleteReplay { claim, outcome } => {
                let before = self
                    .inner
                    .inspect(selection, id)
                    .await?
                    .ok_or(DeadLetterRecoveryError::NotFound)?;
                // Encryption uses fresh nonces; compare decrypted receipts for
                // idempotence rather than comparing independently encrypted bytes.
                if before.replay_outcome.is_some()
                    && matches!(&before.status, DeadLetterStatus::Replayed { claim: prior, .. }
                        | DeadLetterStatus::Acknowledged { claim: prior, .. }
                        | DeadLetterStatus::Discarded { claim: prior, .. } if prior == claim)
                {
                    let record = self.decode_record(before);
                    if !record.receipt_unavailable
                        && record.replay_outcome.as_ref() == Some(outcome)
                    {
                        return Ok(DeadLetterTransition {
                            record,
                            applied: false,
                        });
                    }
                    return Err(DeadLetterRecoveryError::Conflict(
                        "recorded replay receipt differs or cannot be decrypted".into(),
                    ));
                }
                let encrypted = self.encode_value(outcome).map_err(|_| {
                    DeadLetterRecoveryError::Storage(
                        "receipt encryption unavailable; original retained".into(),
                    )
                })?;
                let mut result = self
                    .inner
                    .transition(
                        selection,
                        id,
                        &DeadLetterCommand::CompleteReplay {
                            claim: claim.clone(),
                            outcome: encrypted,
                        },
                    )
                    .await?;
                result.record = self.decode_record(result.record);
                Ok(result)
            }
            _ => {
                let mut result = self.inner.transition(selection, id, command).await?;
                result.record = self.decode_record(result.record);
                Ok(result)
            }
        }
    }

    pub(super) async fn import_entry(&self, entry: DeadLetterEntry) -> Result<(), DeadLetterError> {
        let selection = DeadLetterSelection {
            scope: acteon_core::TenantContext::new(
                entry.action.namespace.as_str(),
                entry.action.tenant.as_str(),
            ),
            operations: vec![(
                entry.action.provider.to_string(),
                entry.action.action_type.clone(),
            )],
        };
        if self.same_import(&selection, &entry).await? {
            return Ok(());
        }
        let mut encrypted = entry.clone();
        encrypted.action.payload = self.encode_value(&entry.action.payload)?;
        match self.inner.push_entry(encrypted).await {
            Ok(()) => Ok(()),
            Err(_) => {
                if self.same_import(&selection, &entry).await? {
                    Ok(())
                } else {
                    Err(self.failure("storage"))
                }
            }
        }
    }

    async fn same_import(
        &self,
        selection: &DeadLetterSelection,
        entry: &DeadLetterEntry,
    ) -> Result<bool, DeadLetterError> {
        let existing = self
            .inner
            .inspect(selection, &entry.id)
            .await
            .map_err(|_| self.failure("storage"))?;
        let Some(existing) = existing else {
            return Ok(false);
        };
        let existing = self.decode_record(existing);
        if existing.payload_unavailable {
            return Err(self.failure("import decryption"));
        }
        let encode = |entry: &DeadLetterEntry| {
            serde_json::to_value(entry).map_err(|_| self.failure("serialization"))
        };
        if encode(&existing.entry)? == encode(entry)? {
            Ok(true)
        } else {
            Err(DeadLetterError("failure identity already exists".into()))
        }
    }
}
