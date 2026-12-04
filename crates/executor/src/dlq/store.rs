//! Durable recovery records over the configured state backend. The canonical
//! row is sufficient for recovery: no destructive dequeue or secondary claim
//! index is involved in a state transition.

use super::recovery::{
    self, DeadLetterCommand, DeadLetterPage, DeadLetterRecord, DeadLetterRecoveryError,
    DeadLetterTransition,
};
use super::{DeadLetterEntry, DeadLetterError, DeadLetterSelection, DeadLetterSink};
use acteon_core::Action;
use acteon_state::{
    BatchChange, BatchCondition, ConditionalMutation, KeyKind, StateKey, StateStore,
};
use acteon_time::Clock;
use async_trait::async_trait;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, SystemTime};

const KIND: &str = "dead_letter_v2";

pub struct StateDeadLetterSink {
    store: Arc<dyn StateStore>,
    clock: Arc<dyn Clock>,
    retention: Option<Duration>,
    cleanup_cursor: Mutex<Option<String>>,
    failures: AtomicU64,
}

impl StateDeadLetterSink {
    #[must_use]
    pub fn new(
        store: Arc<dyn StateStore>,
        clock: Arc<dyn Clock>,
        retention: Option<Duration>,
    ) -> Self {
        Self {
            store,
            clock,
            retention,
            cleanup_cursor: Mutex::new(None),
            failures: AtomicU64::new(0),
        }
    }

    fn key(namespace: &str, tenant: &str, id: &str) -> StateKey {
        StateKey::new(namespace, tenant, KeyKind::Custom(KIND.into()), id)
    }

    fn entry_key(entry: &DeadLetterEntry) -> StateKey {
        Self::key(
            entry.action.namespace.as_str(),
            entry.action.tenant.as_str(),
            &entry.id,
        )
    }

    fn decode(key: &StateKey, raw: &str) -> Result<DeadLetterRecord, DeadLetterRecoveryError> {
        let record: DeadLetterRecord = serde_json::from_str(raw)?;
        recovery::validate_entry(&record.entry)?;
        if Self::entry_key(&record.entry) != *key {
            return Err(DeadLetterRecoveryError::Storage(
                "canonical failure identity mismatch".into(),
            ));
        }
        Ok(record)
    }

    async fn insert(&self, entry: DeadLetterEntry) -> Result<(), DeadLetterRecoveryError> {
        recovery::validate_entry(&entry)?;
        let key = Self::entry_key(&entry);
        let record = DeadLetterRecord::new(entry);
        let raw = serde_json::to_string(&record)?;
        if self
            .store
            .conditional_batch(&[ConditionalMutation {
                key: &key,
                condition: BatchCondition::Absent,
                change: BatchChange::Put(&raw),
            }])
            .await?
        {
            return Ok(());
        }
        let Some((existing, _)) = self.store.get_versioned(&key).await? else {
            return Err(DeadLetterRecoveryError::Conflict(
                "failure identity changed during insertion".into(),
            ));
        };
        let existing = Self::decode(&key, &existing)?;
        if serde_json::to_value(&existing.entry)? == serde_json::to_value(&record.entry)? {
            Ok(())
        } else {
            Err(DeadLetterRecoveryError::Conflict(
                "failure identity already exists".into(),
            ))
        }
    }

    async fn count(
        &self,
        selection: Option<&DeadLetterSelection>,
    ) -> Result<usize, DeadLetterRecoveryError> {
        let mut cursor = None;
        let mut count = 0;
        loop {
            let page = if let Some(selection) = selection {
                self.store
                    .scan_keys_page_bounded(
                        &selection.scope.namespace,
                        &selection.scope.tenant,
                        KeyKind::Custom(KIND.into()),
                        None,
                        cursor.as_deref(),
                        100,
                    )
                    .await?
            } else {
                self.store
                    .scan_keys_by_kind_page_bounded(
                        KeyKind::Custom(KIND.into()),
                        cursor.as_deref(),
                        100,
                    )
                    .await?
            };
            for (key, raw) in page.entries {
                let record: DeadLetterRecord = serde_json::from_str(&raw)?;
                if Self::entry_key(&record.entry).to_string() == key
                    && !record.resolved()
                    && selection.is_none_or(|selection| selection.matches(&record.entry.action))
                {
                    count += 1;
                }
            }
            cursor = page.next_cursor;
            if cursor.is_none() {
                return Ok(count);
            }
        }
    }

    async fn cleanup_page(&self) -> Result<usize, DeadLetterRecoveryError> {
        let cursor = self
            .cleanup_cursor
            .lock()
            .expect("DLQ cleanup cursor poisoned")
            .clone();
        let page = self
            .store
            .scan_keys_by_kind_page_bounded(KeyKind::Custom(KIND.into()), cursor.as_deref(), 100)
            .await?;
        let now: SystemTime = self.clock.now().into();
        let mut removed = 0;
        for (canonical, raw) in page.entries {
            let record: DeadLetterRecord = serde_json::from_str(&raw)?;
            let key = Self::entry_key(&record.entry);
            if key.to_string() != canonical || !record.can_expire(now, self.retention) {
                continue;
            }
            let Some((current, version)) = self.store.get_versioned(&key).await? else {
                continue;
            };
            if current != raw {
                continue;
            }
            if self
                .store
                .conditional_batch(&[ConditionalMutation {
                    key: &key,
                    condition: BatchCondition::Matches {
                        version,
                        value: &raw,
                    },
                    change: BatchChange::Delete,
                }])
                .await?
            {
                removed += 1;
            }
        }
        *self
            .cleanup_cursor
            .lock()
            .expect("DLQ cleanup cursor poisoned") = page.next_cursor;
        Ok(removed)
    }

    fn failed(&self) {
        self.failures.fetch_add(1, Ordering::Relaxed);
    }
}

#[async_trait]
impl DeadLetterSink for StateDeadLetterSink {
    fn supports_recovery(&self) -> bool {
        true
    }
    fn failure_count(&self) -> u64 {
        self.failures.load(Ordering::Relaxed)
    }

    async fn push(
        &self,
        action: Action,
        error: String,
        attempts: u32,
    ) -> Result<(), DeadLetterError> {
        self.push_entry(DeadLetterEntry {
            id: uuid::Uuid::new_v4().to_string(),
            action,
            failed_provider: None,
            error,
            attempts,
            timestamp: self.clock.now().into(),
        })
        .await
    }

    async fn push_entry(&self, entry: DeadLetterEntry) -> Result<(), DeadLetterError> {
        self.insert(entry).await.map_err(|error| {
            self.failed();
            DeadLetterError(error.to_string())
        })
    }

    async fn inspect(
        &self,
        selection: &DeadLetterSelection,
        id: &str,
    ) -> Result<Option<DeadLetterRecord>, DeadLetterRecoveryError> {
        let key = Self::key(&selection.scope.namespace, &selection.scope.tenant, id);
        let Some((raw, _)) = self.store.get_versioned(&key).await? else {
            return Ok(None);
        };
        let record = Self::decode(&key, &raw)?;
        Ok(selection.matches(&record.entry.action).then_some(record))
    }

    async fn page(
        &self,
        selection: &DeadLetterSelection,
        after: Option<&str>,
        limit: usize,
    ) -> Result<DeadLetterPage, DeadLetterRecoveryError> {
        recovery::validate_page(limit)?;
        let page = self
            .store
            .scan_keys_page_bounded(
                &selection.scope.namespace,
                &selection.scope.tenant,
                KeyKind::Custom(KIND.into()),
                None,
                after,
                limit,
            )
            .await?;
        let mut entries = Vec::new();
        for (canonical, raw) in page.entries {
            let record: DeadLetterRecord = serde_json::from_str(&raw)?;
            let key = Self::entry_key(&record.entry);
            if key.to_string() != canonical {
                return Err(DeadLetterRecoveryError::Storage(
                    "canonical failure identity mismatch".into(),
                ));
            }
            recovery::validate_entry(&record.entry)?;
            if selection.matches(&record.entry.action) {
                entries.push(record);
            }
        }
        Ok(DeadLetterPage {
            entries,
            next_cursor: page.next_cursor,
            examined: page.examined,
        })
    }

    async fn transition(
        &self,
        selection: &DeadLetterSelection,
        id: &str,
        command: &DeadLetterCommand,
    ) -> Result<DeadLetterTransition, DeadLetterRecoveryError> {
        let key = Self::key(&selection.scope.namespace, &selection.scope.tenant, id);
        for _ in 0..8 {
            let Some((raw, version)) = self.store.get_versioned(&key).await? else {
                return Err(DeadLetterRecoveryError::NotFound);
            };
            let mut record = Self::decode(&key, &raw)?;
            if !selection.matches(&record.entry.action) {
                return Err(DeadLetterRecoveryError::NotFound);
            }
            let applied = record.apply(command, self.clock.now().into())?;
            if !applied {
                return Ok(DeadLetterTransition { record, applied });
            }
            let replacement = serde_json::to_string(&record)?;
            if self
                .store
                .conditional_batch(&[ConditionalMutation {
                    key: &key,
                    condition: BatchCondition::Matches {
                        version,
                        value: &raw,
                    },
                    change: BatchChange::Put(&replacement),
                }])
                .await?
            {
                return Ok(DeadLetterTransition { record, applied });
            }
        }
        Err(DeadLetterRecoveryError::Conflict(
            "failure changed repeatedly; retry".into(),
        ))
    }

    // Durable sinks refuse destructive legacy APIs. Callers must explicitly
    // claim and acknowledge/discard so a retained receipt survives response loss.
    async fn drain(&self) -> Vec<DeadLetterEntry> {
        self.failed();
        Vec::new()
    }
    async fn drain_selected(&self, _selection: &DeadLetterSelection) -> Vec<DeadLetterEntry> {
        self.failed();
        Vec::new()
    }

    async fn len_selected(&self, selection: &DeadLetterSelection) -> usize {
        self.count(Some(selection)).await.unwrap_or_else(|_| {
            self.failed();
            0
        })
    }
    async fn len(&self) -> usize {
        self.count(None).await.unwrap_or_else(|_| {
            self.failed();
            0
        })
    }
    async fn cleanup_expired(&self) -> usize {
        self.cleanup_page().await.unwrap_or_else(|_| {
            self.failed();
            0
        })
    }
}
