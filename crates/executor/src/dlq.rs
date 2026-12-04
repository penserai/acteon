use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use acteon_core::Action;
use acteon_time::{Clock, SystemClock};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

pub mod recovery;
mod source;
pub mod store;
use recovery::{
    DeadLetterCommand, DeadLetterPage, DeadLetterRecord, DeadLetterRecoveryError,
    DeadLetterTransition,
};
pub(crate) use source::original_action;
pub use source::with_original_action;

/// An entry in the dead-letter queue representing a permanently failed action.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeadLetterEntry {
    /// Stable identity of this failure, independent of the action's identity.
    pub id: String,
    /// The action that could not be executed successfully.
    pub action: Action,
    /// Actual selected provider when the gateway transformed or rerouted the
    /// original request. Replay still starts from `action` and current policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_provider: Option<String>,
    /// Human-readable description of the final error.
    pub error: String,
    /// Number of execution attempts made before the action was abandoned.
    pub attempts: u32,
    /// Wall-clock time at which the entry was created.
    pub timestamp: SystemTime,
}

/// A failed dead-letter write. Callers must not assume the action was retained.
#[derive(Debug, thiserror::Error)]
#[error("dead-letter persistence failed: {0}")]
pub struct DeadLetterError(pub String);

/// Exact credential context and permitted provider/action pairs for a DLQ read.
#[derive(Debug, Clone)]
pub struct DeadLetterSelection {
    pub scope: acteon_core::TenantContext,
    /// Each pair permits one provider and action type; `*` matches any value.
    pub operations: Vec<(String, String)>,
}

impl DeadLetterSelection {
    #[must_use]
    pub fn matches(&self, action: &Action) -> bool {
        self.scope
            .matches(action.namespace.as_str(), action.tenant.as_str())
            && self.operations.iter().any(|(provider, action_type)| {
                (provider == "*" || provider == action.provider.as_str())
                    && (action_type == "*" || action_type == &action.action_type)
            })
    }
}

/// Trait for dead-letter queue backends.
///
/// Implementations must be `Send + Sync` for use across async tasks.
#[async_trait]
pub trait DeadLetterSink: Send + Sync {
    /// Whether inspection and fenced recovery operations are supported.
    fn supports_recovery(&self) -> bool {
        false
    }

    /// Preserve the original failure identity and timestamp when importing an entry.
    async fn push_entry(&self, _entry: DeadLetterEntry) -> Result<(), DeadLetterError> {
        Err(DeadLetterError(
            "entry-preserving writes are unsupported".into(),
        ))
    }

    /// Read without removing or leasing an entry. Includes resolved receipts.
    async fn inspect(
        &self,
        _selection: &DeadLetterSelection,
        _id: &str,
    ) -> Result<Option<DeadLetterRecord>, DeadLetterRecoveryError> {
        Err(DeadLetterRecoveryError::Unsupported)
    }

    /// One bounded page; an empty result can still have a continuation cursor.
    async fn page(
        &self,
        _selection: &DeadLetterSelection,
        _after: Option<&str>,
        _limit: usize,
    ) -> Result<DeadLetterPage, DeadLetterRecoveryError> {
        Err(DeadLetterRecoveryError::Unsupported)
    }

    /// Apply an authorized, value/version-fenced recovery transition.
    async fn transition(
        &self,
        _selection: &DeadLetterSelection,
        _id: &str,
        _command: &DeadLetterCommand,
    ) -> Result<DeadLetterTransition, DeadLetterRecoveryError> {
        Err(DeadLetterRecoveryError::Unsupported)
    }

    /// Legacy in-process extraction: transform while retaining the source,
    /// then remove only entries whose transform succeeded. Custom sinks must
    /// implement this atomically; destructive drain/reinsert is not a fallback.
    async fn drain_transform(
        &self,
        _selection: Option<&DeadLetterSelection>,
        _transform: &(
             dyn for<'entry> Fn(&'entry DeadLetterEntry) -> Option<DeadLetterEntry> + Send + Sync
         ),
    ) -> Result<Vec<DeadLetterEntry>, DeadLetterError> {
        Err(DeadLetterError(
            "atomic transformed extraction is unsupported".into(),
        ))
    }
    /// Append a failed action to the dead-letter queue.
    async fn push(
        &self,
        action: Action,
        error: String,
        attempts: u32,
    ) -> Result<(), DeadLetterError>;

    /// Cumulative storage or encryption failures since this sink was started.
    fn failure_count(&self) -> u64 {
        0
    }

    /// Drain all entries from the queue, returning them.
    async fn drain(&self) -> Vec<DeadLetterEntry>;

    /// Atomically remove only matching entries, preserving all other entries.
    async fn drain_selected(&self, selection: &DeadLetterSelection) -> Vec<DeadLetterEntry>;

    /// Count entries inside this exact context and operation grant set.
    async fn len_selected(&self, selection: &DeadLetterSelection) -> usize;

    /// Remove entries older than the sink's configured retention window.
    ///
    /// Sinks without a local retention policy return zero. Persistent sinks
    /// should enforce retention in their backend; this hook lets in-memory
    /// sinks participate in the gateway's periodic cleanup cadence.
    async fn cleanup_expired(&self) -> usize {
        0
    }

    /// Return the number of entries in the queue.
    async fn len(&self) -> usize;

    /// Return true if the queue is empty.
    async fn is_empty(&self) -> bool {
        self.len().await == 0
    }
}

/// In-memory dead-letter queue for actions that exhausted all retry attempts.
///
/// The DLQ is a simple append-only buffer guarded by a [`Mutex`]. In a
/// production system this would be backed by durable storage (e.g. a database
/// or message queue). The current implementation is suitable for tests and
/// development.
///
/// # Thread safety
///
/// All methods acquire the internal lock for the minimum duration needed.
/// Because the lock is a standard `Mutex` (not `tokio::sync::Mutex`), callers
/// must not hold the lock across `.await` points. The public API ensures this
/// by never returning a guard.
pub struct DeadLetterQueue {
    entries: Mutex<MemoryEntries>,
    clock: Arc<dyn Clock>,
    retention: Option<Duration>,
}

#[derive(Default)]
struct MemoryEntries {
    records: Vec<DeadLetterRecord>,
    scoped: BTreeMap<(String, String, String), usize>,
}

impl MemoryEntries {
    fn key(entry: &DeadLetterEntry) -> (String, String, String) {
        (
            entry.action.namespace.to_string(),
            entry.action.tenant.to_string(),
            entry.id.clone(),
        )
    }

    fn push(&mut self, record: DeadLetterRecord) {
        self.scoped
            .insert(Self::key(&record.entry), self.records.len());
        self.records.push(record);
    }

    fn reindex(&mut self) {
        self.scoped = self
            .records
            .iter()
            .enumerate()
            .map(|(index, record)| (Self::key(&record.entry), index))
            .collect();
    }
}

impl DeadLetterQueue {
    /// Create a new empty dead-letter queue.
    ///
    /// # Examples
    ///
    /// ```
    /// use acteon_executor::dlq::DeadLetterQueue;
    ///
    /// let dlq = DeadLetterQueue::new();
    /// assert!(dlq.is_empty());
    /// ```
    pub fn new() -> Self {
        Self::with_clock_and_retention(Arc::new(SystemClock::default()), None)
    }

    /// Create a queue that uses `clock` for timestamps and retention checks.
    #[must_use]
    pub fn with_clock(clock: Arc<dyn Clock>) -> Self {
        Self::with_clock_and_retention(clock, None)
    }

    /// Create a queue with an optional retention window.
    ///
    /// An entry expires when `timestamp + retention <= clock.now()`. A
    /// `None` retention keeps the historical unbounded in-memory behavior.
    #[must_use]
    pub fn with_clock_and_retention(clock: Arc<dyn Clock>, retention: Option<Duration>) -> Self {
        Self {
            entries: Mutex::new(MemoryEntries::default()),
            clock,
            retention,
        }
    }

    /// Append an action to the dead-letter queue.
    ///
    /// The entry is timestamped with the current system time.
    pub fn push(&self, action: Action, error: String, attempts: u32) {
        let entry = DeadLetterEntry {
            id: uuid::Uuid::new_v4().to_string(),
            action,
            failed_provider: None,
            error,
            attempts,
            timestamp: self.clock.now().into(),
        };
        self.entries
            .lock()
            .expect("dlq mutex poisoned")
            .push(DeadLetterRecord::new(entry));
    }

    /// Remove entries whose retention window has elapsed.
    pub fn cleanup_expired(&self) -> usize {
        let now: SystemTime = self.clock.now().into();
        let mut guard = self.entries.lock().expect("dlq mutex poisoned");
        let before = guard.records.len();
        guard
            .records
            .retain(|record| !record.can_expire(now, self.retention));
        guard.reindex();
        before - guard.records.len()
    }

    /// Legacy destructive extraction of available entries as a `Vec`.
    ///
    /// Active claims, replay intents/results and resolved receipts are retained.
    /// Prefer inspection and fenced acknowledgement for recoverable processing.
    pub fn drain(&self) -> Vec<DeadLetterEntry> {
        let mut guard = self.entries.lock().expect("dlq mutex poisoned");
        let now = self.clock.now().into();
        let (selected, retained): (Vec<_>, Vec<_>) = std::mem::take(&mut guard.records)
            .into_iter()
            .partition(|record| record.available_at(now));
        guard.records = retained;
        guard.reindex();
        selected.into_iter().map(|record| record.entry).collect()
    }

    /// Atomically remove authorized entries without touching other tenants.
    pub fn drain_selected(&self, selection: &DeadLetterSelection) -> Vec<DeadLetterEntry> {
        let mut guard = self.entries.lock().expect("dlq mutex poisoned");
        let (selected, retained) = std::mem::take(&mut guard.records)
            .into_iter()
            .partition::<Vec<_>, _>(|record| {
                selection.matches(&record.entry.action)
                    && record.available_at(self.clock.now().into())
            });
        guard.records = retained;
        guard.reindex();
        selected.into_iter().map(|record| record.entry).collect()
    }

    pub fn len_selected(&self, selection: &DeadLetterSelection) -> usize {
        self.entries
            .lock()
            .expect("dlq mutex poisoned")
            .records
            .iter()
            .filter(|record| !record.resolved() && selection.matches(&record.entry.action))
            .count()
    }

    /// Return the number of entries currently in the queue.
    pub fn len(&self) -> usize {
        self.entries
            .lock()
            .expect("dlq mutex poisoned")
            .records
            .iter()
            .filter(|record| !record.resolved())
            .count()
    }

    /// Return `true` if the queue contains no entries.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Default for DeadLetterQueue {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl DeadLetterSink for DeadLetterQueue {
    async fn drain_transform(
        &self,
        selection: Option<&DeadLetterSelection>,
        transform: &(
             dyn for<'entry> Fn(&'entry DeadLetterEntry) -> Option<DeadLetterEntry> + Send + Sync
         ),
    ) -> Result<Vec<DeadLetterEntry>, DeadLetterError> {
        let mut entries = self.entries.lock().expect("dlq mutex poisoned");
        let now = self.clock.now().into();
        let mut selected = Vec::new();
        entries.records.retain(|record| {
            if record.available_at(now)
                && selection.is_none_or(|selection| selection.matches(&record.entry.action))
                && let Some(decoded) = transform(&record.entry)
            {
                selected.push(decoded);
                return false;
            }
            true
        });
        entries.reindex();
        Ok(selected)
    }
    fn supports_recovery(&self) -> bool {
        true
    }

    async fn push_entry(&self, entry: DeadLetterEntry) -> Result<(), DeadLetterError> {
        recovery::validate_entry(&entry).map_err(|error| DeadLetterError(error.to_string()))?;
        let mut entries = self.entries.lock().expect("dlq mutex poisoned");
        if let Some(index) = entries.scoped.get(&MemoryEntries::key(&entry)) {
            let existing = &entries.records[*index];
            return if serde_json::to_value(&existing.entry)
                .map_err(|error| DeadLetterError(error.to_string()))?
                == serde_json::to_value(&entry)
                    .map_err(|error| DeadLetterError(error.to_string()))?
            {
                Ok(())
            } else {
                Err(DeadLetterError("failure identity already exists".into()))
            };
        }
        entries.push(DeadLetterRecord::new(entry));
        Ok(())
    }

    async fn inspect(
        &self,
        selection: &DeadLetterSelection,
        id: &str,
    ) -> Result<Option<DeadLetterRecord>, DeadLetterRecoveryError> {
        let entries = self.entries.lock().expect("dlq mutex poisoned");
        let key = (
            selection.scope.namespace.clone(),
            selection.scope.tenant.clone(),
            id.to_owned(),
        );
        Ok(entries
            .scoped
            .get(&key)
            .map(|index| &entries.records[*index])
            .filter(|record| selection.matches(&record.entry.action))
            .cloned())
    }

    async fn page(
        &self,
        selection: &DeadLetterSelection,
        after: Option<&str>,
        limit: usize,
    ) -> Result<DeadLetterPage, DeadLetterRecoveryError> {
        recovery::validate_page(limit)?;
        let entries = self.entries.lock().expect("dlq mutex poisoned");
        let start = (
            selection.scope.namespace.clone(),
            selection.scope.tenant.clone(),
            after.unwrap_or_default().to_owned(),
        );
        let bound = if after.is_some() {
            std::ops::Bound::Excluded(start)
        } else {
            std::ops::Bound::Included(start)
        };
        let mut candidates: Vec<_> = entries
            .scoped
            .range((bound, std::ops::Bound::Unbounded))
            .take_while(|((namespace, tenant, _), _)| {
                namespace == &selection.scope.namespace && tenant == &selection.scope.tenant
            })
            .take(limit + 1)
            .map(|(_, index)| &entries.records[*index])
            .collect();
        let examined = candidates.len();
        let more = candidates.len() > limit;
        candidates.truncate(limit);
        let next_cursor = if more {
            candidates.last().map(|record| record.entry.id.clone())
        } else {
            None
        };
        Ok(DeadLetterPage {
            entries: candidates
                .into_iter()
                .filter(|record| selection.matches(&record.entry.action))
                .cloned()
                .collect(),
            next_cursor,
            examined,
        })
    }

    async fn transition(
        &self,
        selection: &DeadLetterSelection,
        id: &str,
        command: &DeadLetterCommand,
    ) -> Result<DeadLetterTransition, DeadLetterRecoveryError> {
        let mut entries = self.entries.lock().expect("dlq mutex poisoned");
        let key = (
            selection.scope.namespace.clone(),
            selection.scope.tenant.clone(),
            id.to_owned(),
        );
        let index = *entries
            .scoped
            .get(&key)
            .ok_or(DeadLetterRecoveryError::NotFound)?;
        let record = &mut entries.records[index];
        if !selection.matches(&record.entry.action) {
            return Err(DeadLetterRecoveryError::NotFound);
        }
        let applied = record.apply(command, self.clock.now().into())?;
        Ok(DeadLetterTransition {
            record: record.clone(),
            applied,
        })
    }
    async fn push(
        &self,
        action: Action,
        error: String,
        attempts: u32,
    ) -> Result<(), DeadLetterError> {
        DeadLetterQueue::push(self, action, error, attempts);
        Ok(())
    }

    async fn drain(&self) -> Vec<DeadLetterEntry> {
        DeadLetterQueue::drain(self)
    }

    async fn drain_selected(&self, selection: &DeadLetterSelection) -> Vec<DeadLetterEntry> {
        Self::drain_selected(self, selection)
    }

    async fn len_selected(&self, selection: &DeadLetterSelection) -> usize {
        Self::len_selected(self, selection)
    }

    async fn cleanup_expired(&self) -> usize {
        DeadLetterQueue::cleanup_expired(self)
    }

    async fn len(&self) -> usize {
        DeadLetterQueue::len(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acteon_time::ManualClock;
    use chrono::{TimeZone, Utc};
    use std::sync::Arc;

    fn test_action() -> Action {
        Action::new("ns", "t", "p", "type", serde_json::Value::Null)
    }

    #[test]
    fn new_queue_is_empty() {
        let dlq = DeadLetterQueue::new();
        assert!(dlq.is_empty());
        assert_eq!(dlq.len(), 0);
    }

    #[test]
    fn push_increments_len() {
        let dlq = DeadLetterQueue::new();
        dlq.push(test_action(), "err1".into(), 3);
        assert_eq!(dlq.len(), 1);
        dlq.push(test_action(), "err2".into(), 5);
        assert_eq!(dlq.len(), 2);
        assert!(!dlq.is_empty());
    }

    #[test]
    fn drain_returns_all_entries_and_empties_queue() {
        let dlq = DeadLetterQueue::new();
        dlq.push(test_action(), "e1".into(), 1);
        dlq.push(test_action(), "e2".into(), 2);
        dlq.push(test_action(), "e3".into(), 3);

        let entries = dlq.drain();
        assert_eq!(entries.len(), 3);
        assert!(dlq.is_empty());

        // Verify ordering and content.
        assert_eq!(entries[0].error, "e1");
        assert_eq!(entries[0].attempts, 1);
        assert_eq!(entries[1].error, "e2");
        assert_eq!(entries[2].error, "e3");
        assert_eq!(entries[2].attempts, 3);
    }

    #[test]
    fn drain_on_empty_returns_empty_vec() {
        let dlq = DeadLetterQueue::new();
        let entries = dlq.drain();
        assert!(entries.is_empty());
    }

    #[test]
    fn entries_have_timestamps() {
        let before = SystemTime::now();
        let dlq = DeadLetterQueue::new();
        dlq.push(test_action(), "err".into(), 1);
        let after = SystemTime::now();

        let entries = dlq.drain();
        assert_eq!(entries.len(), 1);
        assert!(entries[0].timestamp >= before);
        assert!(entries[0].timestamp <= after);
    }

    #[test]
    fn default_creates_empty_queue() {
        let dlq = DeadLetterQueue::default();
        assert!(dlq.is_empty());
    }

    #[test]
    fn retention_expires_at_exact_clock_boundary() {
        let clock = Arc::new(ManualClock::new(
            Utc.with_ymd_and_hms(2026, 9, 12, 0, 0, 0).unwrap(),
        ));
        let dlq = DeadLetterQueue::with_clock_and_retention(
            Arc::clone(&clock) as Arc<dyn Clock>,
            Some(Duration::from_secs(10)),
        );
        dlq.push(test_action(), "expired".into(), 1);

        assert_eq!(dlq.cleanup_expired(), 0);
        clock
            .advance_to(Duration::from_secs(9))
            .expect("manual clock advance");
        assert_eq!(dlq.cleanup_expired(), 0);
        clock
            .advance_to(Duration::from_secs(10))
            .expect("manual clock advance");
        assert_eq!(dlq.cleanup_expired(), 1);
        assert_eq!(dlq.cleanup_expired(), 0);
        assert!(dlq.is_empty());
    }

    #[test]
    fn no_retention_preserves_entries() {
        let clock = Arc::new(ManualClock::new(
            Utc.with_ymd_and_hms(2026, 9, 12, 0, 0, 0).unwrap(),
        ));
        let dlq = DeadLetterQueue::with_clock(Arc::clone(&clock) as Arc<dyn Clock>);
        dlq.push(test_action(), "kept".into(), 1);
        clock
            .advance_to(Duration::from_secs(86_400))
            .expect("manual clock advance");
        assert_eq!(dlq.cleanup_expired(), 0);
        assert_eq!(dlq.len(), 1);
    }

    #[test]
    fn selected_drain_preserves_other_contexts_and_operations() {
        let queue = DeadLetterQueue::new();
        for (ns, tenant, provider, action_type) in [
            ("prod", "bank-a", "email", "alert"),
            ("prod", "bank-b", "email", "alert"),
            ("stage", "bank-a", "email", "alert"),
            ("prod", "bank-a", "sms", "alert"),
            ("prod", "bank-a", "email", "receipt"),
        ] {
            queue.push(
                Action::new(ns, tenant, provider, action_type, serde_json::Value::Null),
                "failed".into(),
                1,
            );
        }
        let selection = DeadLetterSelection {
            scope: acteon_core::TenantContext::new("prod", "bank-a"),
            operations: vec![("email".into(), "alert".into())],
        };
        assert_eq!(queue.len_selected(&selection), 1);
        let selected = queue.drain_selected(&selection);
        assert_eq!(selected.len(), 1);
        assert!(selection.matches(&selected[0].action));
        assert_eq!(queue.len_selected(&selection), 0);
        assert_eq!(queue.len(), 4);
        assert!(
            queue
                .drain()
                .iter()
                .all(|entry| !selection.matches(&entry.action))
        );
    }

    #[allow(dead_code)]
    fn _assert_dyn_sink(_: &dyn DeadLetterSink) {}
}
