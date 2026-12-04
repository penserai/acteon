//! Payload encryption at the dead-letter storage boundary.
//! Encryption failures never reach the underlying sink. Unreadable ciphertext
//! is retained in the underlying queue and excluded from redelivery.

use acteon_core::Action;
use acteon_crypto::{CryptoError, PayloadEncryptor};
use acteon_executor::dlq::recovery::{
    DeadLetterCommand, DeadLetterPage, DeadLetterRecord, DeadLetterRecoveryError,
    DeadLetterTransition,
};
use acteon_executor::{DeadLetterEntry, DeadLetterError, DeadLetterSelection, DeadLetterSink};
use async_trait::async_trait;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

mod recovery;

/// Injectable cryptographic boundary, including key-service failure handling.
pub trait DeadLetterCipher: Send + Sync {
    fn encrypt(&self, payload: &serde_json::Value) -> Result<String, CryptoError>;
    fn decrypt(&self, payload: &str) -> Result<serde_json::Value, CryptoError>;
}

impl DeadLetterCipher for PayloadEncryptor {
    fn encrypt(&self, payload: &serde_json::Value) -> Result<String, CryptoError> {
        self.encrypt_json(payload)
    }
    fn decrypt(&self, payload: &str) -> Result<serde_json::Value, CryptoError> {
        self.decrypt_json(payload)
    }
}

/// Encrypts payloads before persistence; failures are counted without logging payloads.
pub struct EncryptingDeadLetterSink {
    inner: Arc<dyn DeadLetterSink>,
    encryptor: Arc<dyn DeadLetterCipher>,
    failures: AtomicU64,
}

impl EncryptingDeadLetterSink {
    pub fn new(inner: Arc<dyn DeadLetterSink>, encryptor: Arc<PayloadEncryptor>) -> Self {
        Self::with_cipher(inner, encryptor)
    }

    pub fn with_cipher(
        inner: Arc<dyn DeadLetterSink>,
        encryptor: Arc<dyn DeadLetterCipher>,
    ) -> Self {
        Self {
            inner,
            encryptor,
            failures: AtomicU64::new(0),
        }
    }

    async fn extract_readable(
        &self,
        selection: Option<&DeadLetterSelection>,
    ) -> Vec<DeadLetterEntry> {
        self.inner
            .drain_transform(selection, &|entry| {
                let mut decoded = entry.clone();
                decoded.action.payload = self.decode_value(&entry.action.payload).ok()?;
                Some(decoded)
            })
            .await
            .unwrap_or_else(|_| {
                self.failure("atomic extraction");
                Vec::new()
            })
    }

    fn failure(&self, operation: &str) -> DeadLetterError {
        self.failures.fetch_add(1, Ordering::Relaxed);
        // Cipher errors may contain sensitive material. Record only the operation.
        tracing::error!(operation, "dead-letter encryption boundary failed");
        DeadLetterError(format!("{operation} failed"))
    }
}

#[async_trait]
impl DeadLetterSink for EncryptingDeadLetterSink {
    fn supports_recovery(&self) -> bool {
        self.inner.supports_recovery()
    }

    async fn push_entry(&self, entry: DeadLetterEntry) -> Result<(), DeadLetterError> {
        self.import_entry(entry).await
    }

    async fn inspect(
        &self,
        selection: &DeadLetterSelection,
        id: &str,
    ) -> Result<Option<DeadLetterRecord>, DeadLetterRecoveryError> {
        Ok(self
            .inner
            .inspect(selection, id)
            .await?
            .map(|record| self.decode_record(record)))
    }

    async fn page(
        &self,
        selection: &DeadLetterSelection,
        after: Option<&str>,
        limit: usize,
    ) -> Result<DeadLetterPage, DeadLetterRecoveryError> {
        let mut page = self.inner.page(selection, after, limit).await?;
        page.entries = page
            .entries
            .into_iter()
            .map(|record| self.decode_record(record))
            .collect();
        Ok(page)
    }

    async fn transition(
        &self,
        selection: &DeadLetterSelection,
        id: &str,
        command: &DeadLetterCommand,
    ) -> Result<DeadLetterTransition, DeadLetterRecoveryError> {
        self.recover_transition(selection, id, command).await
    }
    async fn push(
        &self,
        mut action: Action,
        error: String,
        attempts: u32,
    ) -> Result<(), DeadLetterError> {
        let encrypted = self
            .encryptor
            .encrypt(&action.payload)
            .map_err(|_| self.failure("encryption"))?;
        action.payload = serde_json::Value::String(encrypted);
        self.inner
            .push(action, error, attempts)
            .await
            .map_err(|_| self.failure("storage"))
    }

    fn failure_count(&self) -> u64 {
        self.failures.load(Ordering::Relaxed) + self.inner.failure_count()
    }

    async fn drain(&self) -> Vec<DeadLetterEntry> {
        self.extract_readable(None).await
    }

    async fn drain_selected(&self, selection: &DeadLetterSelection) -> Vec<DeadLetterEntry> {
        self.extract_readable(Some(selection)).await
    }

    async fn len_selected(&self, selection: &DeadLetterSelection) -> usize {
        self.inner.len_selected(selection).await
    }

    async fn cleanup_expired(&self) -> usize {
        self.inner.cleanup_expired().await
    }

    async fn len(&self) -> usize {
        self.inner.len().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acteon_crypto::parse_master_key;
    use acteon_executor::DeadLetterQueue;

    fn test_encryptor() -> Arc<PayloadEncryptor> {
        let key = parse_master_key(&"ab".repeat(32)).unwrap();
        Arc::new(PayloadEncryptor::new(key))
    }

    fn test_action(payload: serde_json::Value) -> Action {
        Action::new("ns", "tenant", "provider", "type", payload)
    }

    #[tokio::test]
    async fn push_encrypts_payload() {
        let inner = Arc::new(DeadLetterQueue::new());
        let enc = test_encryptor();
        let sink =
            EncryptingDeadLetterSink::new(Arc::clone(&inner) as Arc<dyn DeadLetterSink>, enc);

        let action = test_action(serde_json::json!({"secret": "hunter2"}));
        sink.push(action, "test error".into(), 3).await.unwrap();

        // Read directly from inner — payload should be encrypted.
        let entries = inner.drain();
        assert_eq!(entries.len(), 1);
        match &entries[0].action.payload {
            serde_json::Value::String(s) => {
                assert!(
                    acteon_crypto::is_encrypted(s),
                    "inner DLQ should hold encrypted payload"
                );
            }
            other => panic!("expected String(ENC[...]), got {other:?}"),
        }
    }

    #[tokio::test]
    async fn drain_decrypts_payload() {
        let inner: Arc<dyn DeadLetterSink> = Arc::new(DeadLetterQueue::new());
        let enc = test_encryptor();
        let sink = EncryptingDeadLetterSink::new(Arc::clone(&inner), Arc::clone(&enc));

        let original = serde_json::json!({"api_key": "sk-12345", "nested": [1, 2]});
        let action = test_action(original.clone());
        sink.push(action, "err".into(), 1).await.unwrap();

        // Drain through encrypting wrapper — should get back plaintext.
        let entries = sink.drain().await;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].action.payload, original);
        assert_eq!(entries[0].error, "err");
        assert_eq!(entries[0].attempts, 1);
    }

    #[tokio::test]
    async fn len_and_is_empty_delegate() {
        let inner: Arc<dyn DeadLetterSink> = Arc::new(DeadLetterQueue::new());
        let enc = test_encryptor();
        let sink = EncryptingDeadLetterSink::new(Arc::clone(&inner), enc);

        assert!(sink.is_empty().await);
        assert_eq!(sink.len().await, 0);

        sink.push(test_action(serde_json::json!({})), "e".into(), 1)
            .await
            .unwrap();

        assert!(!sink.is_empty().await);
        assert_eq!(sink.len().await, 1);
    }

    #[tokio::test]
    async fn roundtrip_preserves_all_fields() {
        let inner: Arc<dyn DeadLetterSink> = Arc::new(DeadLetterQueue::new());
        let enc = test_encryptor();
        let sink = EncryptingDeadLetterSink::new(Arc::clone(&inner), Arc::clone(&enc));

        let payload = serde_json::json!({
            "user": "alice",
            "ssn": "123-45-6789",
            "nested": {"key": "value"},
            "list": [true, null, 42]
        });
        let action = test_action(payload.clone());
        let action_id = action.id.clone();

        sink.push(action, "permanent failure".into(), 5)
            .await
            .unwrap();

        let entries = sink.drain().await;
        assert_eq!(entries.len(), 1);
        let entry = &entries[0];
        assert_eq!(entry.action.id, action_id);
        assert_eq!(entry.action.payload, payload);
        assert_eq!(entry.error, "permanent failure");
        assert_eq!(entry.attempts, 5);
        assert_eq!(entry.action.namespace.as_str(), "ns");
        assert_eq!(entry.action.tenant.as_str(), "tenant");
    }

    #[tokio::test]
    async fn non_encrypted_payloads_pass_through_on_drain() {
        // Simulate a DLQ entry that was pushed without encryption (e.g.,
        // before encryption was enabled).
        let inner: Arc<dyn DeadLetterSink> = Arc::new(DeadLetterQueue::new());
        let enc = test_encryptor();

        // Push directly to inner (unencrypted).
        let payload = serde_json::json!({"plain": true});
        inner
            .push(test_action(payload.clone()), "e".into(), 1)
            .await
            .unwrap();

        // Drain through encrypting wrapper.
        let sink = EncryptingDeadLetterSink::new(Arc::clone(&inner), enc);
        let entries = sink.drain().await;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].action.payload, payload);
    }
    struct FailingCipher;
    impl DeadLetterCipher for FailingCipher {
        fn encrypt(&self, _: &serde_json::Value) -> Result<String, CryptoError> {
            Err(CryptoError::EncryptionFailed("injected outage".into()))
        }
        fn decrypt(&self, _: &str) -> Result<serde_json::Value, CryptoError> {
            Err(CryptoError::DecryptionFailed)
        }
    }

    #[tokio::test]
    async fn encryption_failure_never_persists_plaintext() {
        let inner = Arc::new(DeadLetterQueue::new());
        let sink = EncryptingDeadLetterSink::with_cipher(inner.clone(), Arc::new(FailingCipher));
        assert!(
            sink.push(
                test_action(serde_json::json!({"secret":"never-store"})),
                "err".into(),
                1
            )
            .await
            .is_err()
        );
        assert!(inner.is_empty());
        assert_eq!(sink.failure_count(), 1);
    }

    #[tokio::test]
    async fn decryption_failure_retains_ciphertext_without_redelivery() {
        let inner = Arc::new(DeadLetterQueue::new());
        let encrypted = test_encryptor()
            .encrypt_json(&serde_json::json!({"secret":"x"}))
            .unwrap();
        inner.push(
            test_action(serde_json::Value::String(encrypted.clone())),
            "err".into(),
            1,
        );
        let sink = EncryptingDeadLetterSink::with_cipher(inner.clone(), Arc::new(FailingCipher));
        assert!(sink.drain().await.is_empty());
        assert_eq!(sink.failure_count(), 1);
        assert_eq!(inner.drain()[0].action.payload, encrypted);
    }

    fn selection() -> DeadLetterSelection {
        DeadLetterSelection {
            scope: acteon_core::TenantContext::new("ns", "tenant"),
            operations: vec![("provider".into(), "type".into())],
        }
    }

    #[tokio::test]
    async fn unreadable_extraction_keeps_identity_and_original_retention_deadline() {
        use acteon_time::ManualClock;
        use chrono::{TimeZone, Utc};
        use std::time::Duration;
        let clock = Arc::new(ManualClock::new(
            Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap(),
        ));
        let inner = Arc::new(DeadLetterQueue::with_clock_and_retention(
            clock.clone(),
            Some(Duration::from_secs(10)),
        ));
        let writer = EncryptingDeadLetterSink::new(inner.clone(), test_encryptor());
        writer
            .push(
                test_action(serde_json::json!({"secret":"original"})),
                "failed".into(),
                2,
            )
            .await
            .unwrap();
        let original = inner
            .page(&selection(), None, 1)
            .await
            .unwrap()
            .entries
            .remove(0);
        clock.advance_to(Duration::from_secs(9)).unwrap();
        let reader = EncryptingDeadLetterSink::with_cipher(inner.clone(), Arc::new(FailingCipher));
        assert!(reader.drain_selected(&selection()).await.is_empty());
        let retained = inner
            .inspect(&selection(), &original.entry.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(retained.entry.timestamp, original.entry.timestamp);
        assert_eq!(retained.entry.action.payload, original.entry.action.payload);
        clock.advance_to(Duration::from_secs(10)).unwrap();
        assert_eq!(inner.cleanup_expired(), 1);
    }

    #[tokio::test]
    async fn unreadable_entries_can_be_inspected_claimed_and_discarded_without_replay() {
        use acteon_executor::dlq::recovery::DeadLetterStatus;
        let inner = Arc::new(DeadLetterQueue::new());
        let writer = EncryptingDeadLetterSink::new(inner.clone(), test_encryptor());
        writer
            .push(
                test_action(serde_json::json!({"secret":"original"})),
                "failed".into(),
                2,
            )
            .await
            .unwrap();
        let original = inner
            .page(&selection(), None, 1)
            .await
            .unwrap()
            .entries
            .remove(0);
        let reader = EncryptingDeadLetterSink::with_cipher(inner.clone(), Arc::new(FailingCipher));
        let viewed = reader
            .inspect(&selection(), &original.entry.id)
            .await
            .unwrap()
            .unwrap();
        assert!(viewed.payload_unavailable);
        assert!(viewed.entry.action.payload.is_null());
        let claimed = reader
            .transition(
                &selection(),
                &original.entry.id,
                &DeadLetterCommand::Claim {
                    request_id: uuid::Uuid::new_v4().to_string(),
                    owner: "operator".into(),
                    lease_seconds: 30,
                },
            )
            .await
            .unwrap();
        let DeadLetterStatus::Claimed { claim, .. } = claimed.record.status else {
            panic!("expected claim");
        };
        assert!(
            reader
                .transition(
                    &selection(),
                    &original.entry.id,
                    &DeadLetterCommand::StartReplay {
                        claim: claim.clone()
                    }
                )
                .await
                .is_err()
        );
        assert!(matches!(
            inner
                .inspect(&selection(), &original.entry.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            DeadLetterStatus::Claimed { .. }
        ));
        reader
            .transition(
                &selection(),
                &original.entry.id,
                &DeadLetterCommand::Discard {
                    claim,
                    reason: "operator discarded unreadable failure".into(),
                },
            )
            .await
            .unwrap();
        let retained = inner
            .inspect(&selection(), &original.entry.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(retained.entry.timestamp, original.entry.timestamp);
        assert_eq!(retained.entry.action.payload, original.entry.action.payload);
        assert!(retained.resolved());
    }

    #[tokio::test]
    async fn encrypted_imports_and_replay_receipts_are_idempotent_and_survive_acknowledgement() {
        for resolve_first in [false, true] {
            use acteon_executor::dlq::recovery::DeadLetterStatus;
            let inner = Arc::new(DeadLetterQueue::new());
            let sink = EncryptingDeadLetterSink::new(inner.clone(), test_encryptor());
            let original = DeadLetterEntry {
                failed_provider: None,
                id: uuid::Uuid::new_v4().to_string(),
                action: test_action(serde_json::json!({"secret":"original"})),
                error: "failed".into(),
                attempts: 2,
                timestamp: std::time::SystemTime::now(),
            };
            sink.push_entry(original.clone()).await.unwrap();
            sink.push_entry(original.clone()).await.unwrap();
            assert_eq!(inner.len(), 1);
            let claimed = sink
                .transition(
                    &selection(),
                    &original.id,
                    &DeadLetterCommand::Claim {
                        request_id: uuid::Uuid::new_v4().to_string(),
                        owner: "operator".into(),
                        lease_seconds: 30,
                    },
                )
                .await
                .unwrap();
            let DeadLetterStatus::Claimed { claim, .. } = claimed.record.status else {
                panic!("expected claim");
            };
            let started = sink
                .transition(
                    &selection(),
                    &original.id,
                    &DeadLetterCommand::StartReplay {
                        claim: claim.clone(),
                    },
                )
                .await
                .unwrap();
            assert!(started.applied);
            assert_eq!(started.record.entry.action.payload, original.action.payload);
            if resolve_first {
                sink.transition(
                    &selection(),
                    &original.id,
                    &DeadLetterCommand::Acknowledge {
                        claim: claim.clone(),
                        receipt: "confirmed".into(),
                    },
                )
                .await
                .unwrap();
            }
            let outcome = serde_json::json!({"secret_response":"sensitive provider response"});
            let complete = DeadLetterCommand::CompleteReplay {
                claim: claim.clone(),
                outcome: outcome.clone(),
            };
            assert!(
                sink.transition(&selection(), &original.id, &complete)
                    .await
                    .unwrap()
                    .applied
            );
            assert!(
                !sink
                    .transition(&selection(), &original.id, &complete)
                    .await
                    .unwrap()
                    .applied
            );
            sink.transition(
                &selection(),
                &original.id,
                &DeadLetterCommand::Acknowledge {
                    claim,
                    receipt: "confirmed".into(),
                },
            )
            .await
            .unwrap();
            let raw = inner
                .inspect(&selection(), &original.id)
                .await
                .unwrap()
                .unwrap();
            assert!(acteon_crypto::is_encrypted(
                raw.replay_outcome.as_ref().unwrap().as_str().unwrap()
            ));
            assert!(
                !serde_json::to_string(&raw)
                    .unwrap()
                    .contains("sensitive provider response")
            );
            let clear = sink
                .inspect(&selection(), &original.id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(clear.replay_outcome.as_ref(), Some(&outcome));
            assert_eq!(clear.entry.timestamp, original.timestamp);
            assert!(clear.resolved());
            assert!(
                !sink
                    .transition(&selection(), &original.id, &complete)
                    .await
                    .unwrap()
                    .applied
            );
        }
    }
}
