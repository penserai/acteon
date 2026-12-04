use std::collections::BTreeSet;
use std::ops::Bound;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use acteon_time::{Clock, SystemClock};
use async_trait::async_trait;
use dashmap::DashMap;

use crate::due::DueEntries;
#[path = "batch.rs"]
mod batch;
use acteon_state::error::StateError;
use acteon_state::key::{KeyKind, StateKey};
use acteon_state::store::{BoundedStateScanPage, CasResult, StateScanPage, StateStore};

/// A single entry in the in-memory store.
#[derive(Debug, Clone)]
struct Entry {
    value: String,
    version: u64,
    expires_at: Option<Duration>,
}

impl Entry {
    /// Returns `true` if this entry has passed its TTL deadline.
    fn is_expired(&self, now: Duration) -> bool {
        self.expires_at.is_some_and(|deadline| now >= deadline)
    }
}

/// Compute the expiry instant from an optional TTL duration.
fn expiry_from_ttl(clock: &dyn Clock, ttl: Option<Duration>) -> Option<Duration> {
    ttl.map(|d| clock.monotonic().saturating_add(d))
}

/// In-memory [`StateStore`] backed by a [`DashMap`].
///
/// Entries are lazily evicted on read when their TTL has elapsed; call
/// [`sweep_expired`](MemoryStateStore::sweep_expired) periodically to also
/// reclaim entries that are never read again. This implementation is fully
/// synchronous internally; the async trait methods return immediately.
pub struct MemoryStateStore {
    clock: Arc<dyn Clock>,
    data: DashMap<String, Entry>,
    /// Ordinary canonical operations share this read barrier. A bounded
    /// multi-key commit takes it exclusively, without holding it across await.
    transaction: RwLock<()>,
    /// Canonical keys ordered within each kind. Mutations take this lock before
    /// touching data, so pages cannot observe partially published index entries.
    /// Live point reads retain `DashMap`'s independent shard concurrency.
    ordered: DashMap<String, Arc<RwLock<BTreeSet<String>>>>,
    /// Ordered deadline/key pairs, with reverse lookup for atomic rescheduling.
    timeout_index: RwLock<DueEntries>,
    chain_ready_index: RwLock<DueEntries>,
}

#[derive(Debug, Default, Clone)]
pub struct MemoryStateSweepCursor {
    kind: Option<String>,
    after: Option<String>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct MemorySweepStats {
    pub examined: usize,
    pub removed: usize,
    pub complete: bool,
}

impl Default for MemoryStateStore {
    fn default() -> Self {
        Self::with_clock(Arc::new(SystemClock::default()))
    }
}

impl std::fmt::Debug for MemoryStateStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryStateStore")
            .field("clock", &self.clock)
            .field("data", &self.data)
            .field("transaction", &"<canonical commit barrier>")
            .field("ordered", &"<per-kind ordered keys>")
            .field("timeout_index", &"<ordered deadlines>")
            .field("chain_ready_index", &"<ordered deadlines>")
            .finish()
    }
}

impl MemoryStateStore {
    /// Create a new, empty in-memory state store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Use a shared clock for TTL decisions. All users of this store must share
    /// its time domain, including gateways and lock managers.
    pub fn with_clock(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            data: DashMap::new(),
            transaction: RwLock::new(()),
            ordered: DashMap::new(),
            timeout_index: RwLock::default(),
            chain_ready_index: RwLock::default(),
        }
    }

    /// Proactively evict every entry whose TTL has elapsed.
    /// Returns the number of data entries removed.
    ///
    /// Expired entries are normally evicted lazily — `Entry::is_expired`
    /// is only consulted when a key is read (`get`, `scan_*`). A TTL'd
    /// entry that is never read again — a one-shot dedup key, a counter
    /// that settles and is never inspected — would otherwise occupy the
    /// map forever, a slow leak in long-running processes. Call this
    /// periodically from a background task to bound memory.
    ///
    /// The `timeout` and `chain_ready` indexes are drained by their
    /// `remove_*_index` counterparts as keys are processed. They hold ordered
    /// deadline/key pairs rather than timestamp buckets that can remain empty.
    pub fn sweep_expired(&self) -> usize {
        let Ok(_transaction) = self.transaction.read() else {
            return 0;
        };
        let mut removed = 0usize;
        // Always acquire the kind index before a data shard, as writers do.
        // This explicitly requested maintenance operation traverses all kinds;
        // bounded background traversals use the page methods instead.
        let indexes: Vec<_> = self
            .ordered
            .iter()
            .map(|entry| Arc::clone(entry.value()))
            .collect();
        for index in indexes {
            if let Ok(mut keys) = index.write() {
                keys.retain(|key| {
                    if self
                        .data
                        .remove_if(key, |_, entry| entry.is_expired(self.clock.monotonic()))
                        .is_some()
                    {
                        removed += 1;
                    }
                    self.data.contains_key(key)
                });
            }
        }

        removed
    }

    /// Examine at most `limit` indexed records and resume from `cursor` on the
    /// next turn. Insertions before the cursor wait for the next traversal;
    /// deletions and expiry at the cursor are harmless because continuation is
    /// exclusive. A completed traversal resets the caller-owned cursor.
    pub fn sweep_expired_bounded(
        &self,
        cursor: &mut MemoryStateSweepCursor,
        limit: usize,
    ) -> MemorySweepStats {
        if limit == 0 {
            return MemorySweepStats::default();
        }
        let Ok(_transaction) = self.transaction.read() else {
            return MemorySweepStats::default();
        };
        let mut kinds: Vec<String> = self
            .ordered
            .iter()
            .map(|entry| entry.key().clone())
            .collect();
        kinds.sort();
        let start = cursor.kind.as_ref().map_or(0, |kind| {
            kinds.partition_point(|candidate| candidate < kind)
        });
        let mut stats = MemorySweepStats::default();
        for kind in kinds.into_iter().skip(start) {
            if cursor.kind.as_ref().is_some_and(|current| current > &kind) {
                continue;
            }
            let after = (cursor.kind.as_deref() == Some(kind.as_str()))
                .then_some(cursor.after.as_deref())
                .flatten();
            let Some(index) = self
                .ordered
                .get(&kind)
                .map(|entry| Arc::clone(entry.value()))
            else {
                continue;
            };
            let candidates: Vec<String> = if let Ok(keys) = index.read() {
                use std::ops::Bound::{Excluded, Unbounded};
                match after {
                    Some(after) => keys
                        .range::<str, _>((Excluded(after), Unbounded))
                        .take(limit - stats.examined)
                        .cloned()
                        .collect(),
                    None => keys.iter().take(limit - stats.examined).cloned().collect(),
                }
            } else {
                Vec::new()
            };
            for key in &candidates {
                let removed = self
                    .data
                    .remove_if(key, |_, entry| entry.is_expired(self.clock.monotonic()))
                    .is_some();
                stats.examined += 1;
                stats.removed += usize::from(removed);
                if (removed || !self.data.contains_key(key))
                    && let Ok(mut keys) = index.write()
                {
                    keys.remove(key);
                }
            }
            if stats.examined >= limit {
                cursor.kind = Some(kind);
                cursor.after = candidates.last().cloned();
                return stats;
            }
            cursor.kind = None;
            cursor.after = None;
        }
        stats.complete = true;
        *cursor = MemoryStateSweepCursor::default();
        stats
    }

    fn delete_version(
        &self,
        key: &StateKey,
        expected_version: u64,
        expected_value: Option<&str>,
    ) -> Result<bool, StateError> {
        let _transaction = self
            .transaction
            .read()
            .map_err(|e| StateError::Backend(e.to_string()))?;
        let rendered = Self::render_key(key);
        let index = self.ordered_index(&key.kind);
        let mut keys = index
            .write()
            .map_err(|e| StateError::Backend(e.to_string()))?;
        let deleted = self
            .data
            .remove_if(&rendered, |_, entry| {
                entry.version == expected_version
                    && expected_value.is_none_or(|value| entry.value == value)
                    && !entry.is_expired(self.clock.monotonic())
            })
            .is_some();
        if deleted {
            keys.remove(&rendered);
        }
        Ok(deleted)
    }

    /// Render a [`StateKey`] into the string used as the map key.
    fn render_key(key: &StateKey) -> String {
        key.canonical()
    }

    fn ordered_index(&self, kind: &KeyKind) -> Arc<RwLock<BTreeSet<String>>> {
        Arc::clone(self.ordered.entry(kind.to_string()).or_default().value())
    }

    fn live_entry(&self, key: &StateKey) -> Result<Option<Entry>, StateError> {
        let _transaction = self
            .transaction
            .read()
            .map_err(|e| StateError::Backend(e.to_string()))?;
        let canonical = Self::render_key(key);
        let entry = self.data.get(&canonical).map(|entry| entry.clone());
        if entry
            .as_ref()
            .is_none_or(|entry| !entry.is_expired(self.clock.monotonic()))
        {
            return Ok(entry);
        }
        let index = self.ordered_index(&key.kind);
        let mut keys = index
            .write()
            .map_err(|e| StateError::Backend(e.to_string()))?;
        // A concurrent replacement may have renewed this key after our read.
        self.data.remove_if(&canonical, |_, entry| {
            entry.is_expired(self.clock.monotonic())
        });
        if !self.data.contains_key(&canonical) {
            keys.remove(&canonical);
        }
        Ok(None)
    }

    fn ordered_page(
        &self,
        kind: &KeyKind,
        prefix: Option<&str>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<BoundedStateScanPage, StateError> {
        let _transaction = self
            .transaction
            .read()
            .map_err(|e| StateError::Backend(e.to_string()))?;
        if !(1..=1_000).contains(&limit) {
            return Err(StateError::Backend("invalid state scan page limit".into()));
        }
        if after.is_some_and(|cursor| match prefix {
            Some(prefix) => !cursor.starts_with(prefix),
            None => !cursor.contains(&format!(":{kind}:")),
        }) {
            return Err(StateError::Backend("invalid state scan page cursor".into()));
        }
        let index = self.ordered_index(kind);
        let keys = index
            .read()
            .map_err(|e| StateError::Backend(e.to_string()))?;
        let start = after.map_or_else(
            || {
                prefix.map_or(Bound::Unbounded, |prefix| {
                    Bound::Included(prefix.to_owned())
                })
            },
            |after| Bound::Excluded(after.to_owned()),
        );
        let mut candidates: Vec<_> = keys
            .range((start, Bound::Unbounded))
            .take_while(|key| prefix.is_none_or(|prefix| key.starts_with(prefix)))
            .take(limit + 1)
            .collect();
        let examined = candidates.len();
        let has_more = examined > limit;
        candidates.truncate(limit);
        // The cursor follows examined keys, including expired keys. A page can
        // be empty and still have a continuation. Never refill by scanning ahead.
        let next_cursor = has_more.then(|| (*candidates[candidates.len() - 1]).clone());
        let now = self.clock.monotonic();
        let entries = candidates
            .into_iter()
            .filter_map(|key| {
                self.data
                    .get(key)
                    .filter(|entry| !entry.is_expired(now))
                    .map(|entry| (key.clone(), entry.value.clone()))
            })
            .collect();
        Ok(BoundedStateScanPage {
            entries,
            next_cursor,
            examined,
            backend_requests: 0,
            index_migration: false,
        })
    }
}

#[async_trait]
impl StateStore for MemoryStateStore {
    async fn conditional_batch(
        &self,
        batch: &[acteon_state::ConditionalMutation<'_>],
    ) -> Result<bool, StateError> {
        self.commit_batch(batch)
    }

    async fn delete_with_receipt(
        &self,
        request: acteon_state::DeleteWithReceipt<'_>,
    ) -> Result<bool, StateError> {
        request.validate()?;
        let _transaction = self
            .transaction
            .write()
            .map_err(|e| StateError::Backend(e.to_string()))?;
        let now = self.clock.monotonic();
        for observed in [request.target, request.guard]
            .into_iter()
            .chain(request.fence)
        {
            if self.data.get(&observed.key.canonical()).is_none_or(|row| {
                row.is_expired(now)
                    || row.version != observed.version
                    || row.value != observed.value
            }) {
                return Ok(false);
            }
        }
        let receipt = request.receipt_key.canonical();
        if self
            .data
            .get(&receipt)
            .is_some_and(|row| !row.is_expired(now))
        {
            return Ok(false);
        }
        // Acquire both index guards before mutating data so poisoning cannot
        // turn an otherwise failed commit into a partial write. Same-kind keys
        // share one guard.
        let target_index = self.ordered_index(&request.target.key.kind);
        let receipt_index = self.ordered_index(&request.receipt_key.kind);
        let mut target_keys = target_index
            .write()
            .map_err(|e| StateError::Backend(e.to_string()))?;
        let mut receipt_keys = if Arc::ptr_eq(&target_index, &receipt_index) {
            None
        } else {
            Some(
                receipt_index
                    .write()
                    .map_err(|e| StateError::Backend(e.to_string()))?,
            )
        };
        self.data.insert(
            receipt.clone(),
            Entry {
                value: request.receipt_value.into(),
                version: 1,
                expires_at: None,
            },
        );
        self.data.remove(&request.target.key.canonical());
        target_keys.remove(&request.target.key.canonical());
        receipt_keys
            .as_mut()
            .map_or(&mut *target_keys, |keys| &mut **keys)
            .insert(receipt);
        Ok(true)
    }

    async fn scan_due_page_bounded(
        &self,
        kind: acteon_state::DueIndex,
        now_ms: i64,
        after: Option<&str>,
        limit: usize,
    ) -> Result<BoundedStateScanPage, StateError> {
        let index = match kind {
            acteon_state::DueIndex::Timeout => &self.timeout_index,
            acteon_state::DueIndex::ChainReady => &self.chain_ready_index,
        };
        index
            .read()
            .map_err(|_| StateError::Backend("due index lock poisoned".into()))?
            .page(kind, now_ms, after, limit)
    }
    async fn check_and_set(
        &self,
        key: &StateKey,
        value: &str,
        ttl: Option<Duration>,
    ) -> Result<bool, StateError> {
        let _transaction = self
            .transaction
            .read()
            .map_err(|e| StateError::Backend(e.to_string()))?;
        let rendered = Self::render_key(key);
        let index = self.ordered_index(&key.kind);
        let mut keys = index
            .write()
            .map_err(|e| StateError::Backend(e.to_string()))?;
        keys.insert(rendered.clone());

        // Check if a live entry already exists.
        if let Some(existing) = self.data.get(&rendered)
            && !existing.is_expired(self.clock.monotonic())
        {
            return Ok(false);
        }
        // Drop the read guard before writing.
        // Remove any expired entry, then try to insert.
        self.data.remove_if(&rendered, |_, entry| {
            entry.is_expired(self.clock.monotonic())
        });

        // Use `entry` API for atomicity: only insert if vacant.
        let was_inserted = match self.data.entry(rendered) {
            dashmap::mapref::entry::Entry::Occupied(_) => false,
            dashmap::mapref::entry::Entry::Vacant(vacant) => {
                vacant.insert(Entry {
                    value: value.to_owned(),
                    version: 1,
                    expires_at: expiry_from_ttl(self.clock.as_ref(), ttl),
                });
                true
            }
        };

        Ok(was_inserted)
    }

    async fn get(&self, key: &StateKey) -> Result<Option<String>, StateError> {
        Ok(self.live_entry(key)?.map(|entry| entry.value))
    }

    async fn get_versioned(&self, key: &StateKey) -> Result<Option<(String, u64)>, StateError> {
        Ok(self
            .live_entry(key)?
            .map(|entry| (entry.value, entry.version)))
    }

    async fn set(
        &self,
        key: &StateKey,
        value: &str,
        ttl: Option<Duration>,
    ) -> Result<(), StateError> {
        let _transaction = self
            .transaction
            .read()
            .map_err(|e| StateError::Backend(e.to_string()))?;
        let rendered = Self::render_key(key);
        let index = self.ordered_index(&key.kind);
        let mut keys = index
            .write()
            .map_err(|e| StateError::Backend(e.to_string()))?;
        keys.insert(rendered.clone());
        let expires_at = expiry_from_ttl(self.clock.as_ref(), ttl);

        self.data
            .entry(rendered)
            .and_modify(|entry| {
                value.clone_into(&mut entry.value);
                entry.version += 1;
                entry.expires_at = expires_at;
            })
            .or_insert_with(|| Entry {
                value: value.to_owned(),
                version: 1,
                expires_at,
            });

        Ok(())
    }

    async fn delete(&self, key: &StateKey) -> Result<bool, StateError> {
        let _transaction = self
            .transaction
            .read()
            .map_err(|e| StateError::Backend(e.to_string()))?;
        let rendered = Self::render_key(key);
        let index = self.ordered_index(&key.kind);
        let mut keys = index
            .write()
            .map_err(|e| StateError::Backend(e.to_string()))?;
        keys.remove(&rendered);

        // Remove, but treat expired entries as "not found".
        match self.data.remove(&rendered) {
            Some((_, entry)) => Ok(!entry.is_expired(self.clock.monotonic())),
            None => Ok(false),
        }
    }

    async fn compare_and_delete(
        &self,
        key: &StateKey,
        expected_version: u64,
    ) -> Result<bool, StateError> {
        self.delete_version(key, expected_version, None)
    }

    async fn compare_and_delete_value(
        &self,
        key: &StateKey,
        expected_version: u64,
        expected_value: &str,
    ) -> Result<bool, StateError> {
        self.delete_version(key, expected_version, Some(expected_value))
    }

    async fn increment(
        &self,
        key: &StateKey,
        delta: i64,
        ttl: Option<Duration>,
    ) -> Result<i64, StateError> {
        let _transaction = self
            .transaction
            .read()
            .map_err(|e| StateError::Backend(e.to_string()))?;
        let rendered = Self::render_key(key);
        let index = self.ordered_index(&key.kind);
        let mut keys = index
            .write()
            .map_err(|e| StateError::Backend(e.to_string()))?;
        keys.insert(rendered.clone());
        let expires_at = expiry_from_ttl(self.clock.as_ref(), ttl);

        // Remove any expired entry first so the counter starts fresh.
        self.data.remove_if(&rendered, |_, entry| {
            entry.is_expired(self.clock.monotonic())
        });

        let mut ref_mut = self.data.entry(rendered).or_insert_with(|| Entry {
            value: "0".to_owned(),
            version: 1,
            expires_at,
        });

        let current: i64 = ref_mut
            .value
            .parse()
            .map_err(|e: std::num::ParseIntError| {
                StateError::Serialization(format!("counter value is not an integer: {e}"))
            })?;

        let new_value = current
            .checked_add(delta)
            .ok_or_else(|| StateError::Backend("counter overflow".into()))?;
        ref_mut.value = new_value.to_string();
        ref_mut.version += 1;
        if let Some(ea) = expires_at {
            ref_mut.expires_at = Some(ea);
        }

        Ok(new_value)
    }

    async fn compare_and_swap(
        &self,
        key: &StateKey,
        expected_version: u64,
        new_value: &str,
        ttl: Option<Duration>,
    ) -> Result<CasResult, StateError> {
        let _transaction = self
            .transaction
            .read()
            .map_err(|e| StateError::Backend(e.to_string()))?;
        let rendered = Self::render_key(key);
        let index = self.ordered_index(&key.kind);
        let mut keys = index
            .write()
            .map_err(|e| StateError::Backend(e.to_string()))?;
        keys.insert(rendered.clone());

        // Remove expired entries so they appear as missing.
        self.data.remove_if(&rendered, |_, entry| {
            entry.is_expired(self.clock.monotonic())
        });

        let Some(mut entry) = self.data.get_mut(&rendered) else {
            keys.remove(&rendered);
            return Ok(CasResult::Conflict {
                current_value: None,
                current_version: 0,
            });
        };

        if entry.version != expected_version {
            return Ok(CasResult::Conflict {
                current_value: Some(entry.value.clone()),
                current_version: entry.version,
            });
        }

        new_value.clone_into(&mut entry.value);
        entry.version += 1;
        entry.expires_at = expiry_from_ttl(self.clock.as_ref(), ttl);

        Ok(CasResult::Ok)
    }

    async fn scan_keys(
        &self,
        namespace: &str,
        tenant: &str,
        kind: KeyKind,
        prefix: Option<&str>,
    ) -> Result<Vec<(String, String)>, StateError> {
        let _transaction = self
            .transaction
            .read()
            .map_err(|e| StateError::Backend(e.to_string()))?;
        // Build the key prefix to match
        let key_prefix = format!("{namespace}:{tenant}:{kind}:");
        let full_prefix = match prefix {
            Some(p) => format!("{key_prefix}{p}"),
            None => key_prefix,
        };

        let mut results = Vec::new();

        for entry in &self.data {
            let key = entry.key();
            if key.starts_with(&full_prefix) && !entry.value().is_expired(self.clock.monotonic()) {
                results.push((key.clone(), entry.value().value.clone()));
            }
        }

        Ok(results)
    }

    async fn scan_keys_by_kind(&self, kind: KeyKind) -> Result<Vec<(String, String)>, StateError> {
        let _transaction = self
            .transaction
            .read()
            .map_err(|e| StateError::Backend(e.to_string()))?;
        // Keys are formatted as "{namespace}:{tenant}:{kind}:{id}"
        // We need to find all keys where the third segment matches the kind.
        let kind_str = kind.to_string();
        let mut results = Vec::new();

        for entry in &self.data {
            let key = entry.key();
            // Parse the key to extract the kind segment
            let parts: Vec<&str> = key.splitn(4, ':').collect();
            if parts.len() >= 3
                && parts[2] == kind_str
                && !entry.value().is_expired(self.clock.monotonic())
            {
                results.push((key.clone(), entry.value().value.clone()));
            }
        }

        Ok(results)
    }

    async fn scan_keys_page(
        &self,
        namespace: &str,
        tenant: &str,
        kind: KeyKind,
        prefix: Option<&str>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<StateScanPage, StateError> {
        let prefix = format!("{namespace}:{tenant}:{kind}:{}", prefix.unwrap_or_default());
        self.ordered_page(&kind, Some(&prefix), after, limit)
            .map(Into::into)
    }

    async fn scan_keys_by_kind_page(
        &self,
        kind: KeyKind,
        after: Option<&str>,
        limit: usize,
    ) -> Result<StateScanPage, StateError> {
        self.ordered_page(&kind, None, after, limit).map(Into::into)
    }

    async fn scan_keys_page_bounded(
        &self,
        namespace: &str,
        tenant: &str,
        kind: KeyKind,
        prefix: Option<&str>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<BoundedStateScanPage, StateError> {
        let prefix = format!("{namespace}:{tenant}:{kind}:{}", prefix.unwrap_or_default());
        self.ordered_page(&kind, Some(&prefix), after, limit)
    }

    async fn scan_keys_by_kind_page_bounded(
        &self,
        kind: KeyKind,
        after: Option<&str>,
        limit: usize,
    ) -> Result<BoundedStateScanPage, StateError> {
        self.ordered_page(&kind, None, after, limit)
    }

    async fn index_timeout(&self, key: &StateKey, expires_at_ms: i64) -> Result<(), StateError> {
        let canonical = Self::render_key(key);
        let mut index = self
            .timeout_index
            .write()
            .map_err(|_| StateError::Backend("timeout index lock poisoned".into()))?;
        index.insert(canonical, expires_at_ms);
        Ok(())
    }

    async fn remove_timeout_index(&self, key: &StateKey) -> Result<(), StateError> {
        let canonical = Self::render_key(key);
        let mut index = self
            .timeout_index
            .write()
            .map_err(|_| StateError::Backend("timeout index lock poisoned".into()))?;
        index.remove(&canonical);
        Ok(())
    }

    async fn get_expired_timeouts(&self, now_ms: i64) -> Result<Vec<String>, StateError> {
        let index = self
            .timeout_index
            .read()
            .map_err(|_| StateError::Backend("timeout index lock poisoned".into()))?;

        Ok(index.all_due(now_ms))
    }

    async fn index_chain_ready(&self, key: &StateKey, ready_at_ms: i64) -> Result<(), StateError> {
        let canonical = Self::render_key(key);
        let mut index = self
            .chain_ready_index
            .write()
            .map_err(|_| StateError::Backend("chain ready index lock poisoned".into()))?;
        index.insert(canonical, ready_at_ms);
        Ok(())
    }

    async fn remove_chain_ready_index(&self, key: &StateKey) -> Result<(), StateError> {
        let canonical = Self::render_key(key);
        let mut index = self
            .chain_ready_index
            .write()
            .map_err(|_| StateError::Backend("chain ready index lock poisoned".into()))?;
        index.remove(&canonical);
        Ok(())
    }

    async fn get_ready_chains(&self, now_ms: i64) -> Result<Vec<String>, StateError> {
        let index = self
            .chain_ready_index
            .read()
            .map_err(|_| StateError::Backend("chain ready index lock poisoned".into()))?;

        Ok(index.all_due(now_ms))
    }
}

#[cfg(test)]
mod tests {

    #[tokio::test]
    async fn manual_clock_expires_versioned_counters_and_cas_at_the_deadline() {
        let clock = std::sync::Arc::new(acteon_time::ManualClock::new(
            chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
        ));
        let store = MemoryStateStore::with_clock(clock.clone());
        let key = test_key(KeyKind::Counter, "boundary");
        store
            .set(&key, "40", Some(Duration::from_secs(1)))
            .await
            .unwrap();
        clock.advance_to(Duration::from_millis(999)).unwrap();
        let version = store.get_versioned(&key).await.unwrap().unwrap().1;
        clock.advance_to(Duration::from_secs(1)).unwrap();
        assert_eq!(
            store
                .compare_and_swap(&key, version, "99", None)
                .await
                .unwrap(),
            CasResult::Conflict {
                current_value: None,
                current_version: 0
            }
        );
        assert_eq!(
            store
                .increment(&key, 2, Some(Duration::from_secs(1)))
                .await
                .unwrap(),
            2
        );
        clock.advance_to(Duration::from_secs(2)).unwrap();
        assert_eq!(store.get_versioned(&key).await.unwrap(), None);
        assert!(store.check_and_set(&key, "new", None).await.unwrap());
        assert_eq!(store.get(&key).await.unwrap().as_deref(), Some("new"));
    }
    use std::time::Duration;

    use acteon_state::key::{KeyKind, StateKey};
    use acteon_state::testing::run_store_conformance_tests;

    use super::*;

    fn test_key(kind: KeyKind, id: &str) -> StateKey {
        StateKey::new("test-ns", "test-tenant", kind, id)
    }

    #[tokio::test]
    async fn conformance() {
        let store = MemoryStateStore::new();
        run_store_conformance_tests(&store)
            .await
            .expect("conformance tests should pass");
        acteon_state::testing::run_bounded_scan_conformance_tests(&store)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn ordered_pages_are_bounded_and_resume_after_the_last_key() {
        let store = MemoryStateStore::new();
        for id in ["c", "a", "d", "b"] {
            store
                .set(&test_key(KeyKind::State, id), id, None)
                .await
                .unwrap();
        }
        let first = store
            .scan_keys_page("test-ns", "test-tenant", KeyKind::State, None, None, 2)
            .await
            .unwrap();
        assert_eq!(
            first
                .entries
                .iter()
                .map(|(_, value)| value.as_str())
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
        let second = store
            .scan_keys_page(
                "test-ns",
                "test-tenant",
                KeyKind::State,
                None,
                first.next_cursor.as_deref(),
                2,
            )
            .await
            .unwrap();
        assert_eq!(
            second
                .entries
                .iter()
                .map(|(_, value)| value.as_str())
                .collect::<Vec<_>>(),
            ["c", "d"]
        );
        assert!(second.next_cursor.is_none());
    }

    #[tokio::test]
    async fn expired_rows_consume_the_page_budget_and_preserve_cursor_progress() {
        let clock = Arc::new(acteon_time::ManualClock::new(chrono::Utc::now()));
        let store = MemoryStateStore::with_clock(clock.clone());
        for number in 0..128 {
            store
                .set(
                    &test_key(KeyKind::State, &format!("expired-{number:03}")),
                    "expired",
                    Some(Duration::from_secs(1)),
                )
                .await
                .unwrap();
        }
        store
            .set(&test_key(KeyKind::State, "live"), "live", None)
            .await
            .unwrap();
        clock.advance_to(Duration::from_secs(1)).unwrap();
        for scoped in [true, false] {
            let mut cursor = None;
            let mut seen = Vec::new();
            for page_number in 0..9 {
                let page = if scoped {
                    store
                        .scan_keys_page_bounded(
                            "test-ns",
                            "test-tenant",
                            KeyKind::State,
                            None,
                            cursor.as_deref(),
                            16,
                        )
                        .await
                        .unwrap()
                } else {
                    store
                        .scan_keys_by_kind_page_bounded(KeyKind::State, cursor.as_deref(), 16)
                        .await
                        .unwrap()
                };
                assert!(page.examined <= 17);
                assert_eq!(page.backend_requests, 0);
                if page_number < 8 {
                    assert!(
                        page.entries.is_empty(),
                        "expired rows must consume the work budget"
                    );
                    assert!(page.next_cursor.is_some());
                    assert_ne!(page.next_cursor, cursor);
                } else {
                    assert!(page.next_cursor.is_none());
                }
                seen.extend(page.entries.into_iter().map(|(_, value)| value));
                cursor = page.next_cursor;
            }
            assert_eq!(seen, vec!["live"]);
        }
    }

    #[tokio::test]
    async fn ordered_cursor_survives_deletion_and_mutations_keep_discovery_complete() {
        let store = MemoryStateStore::new();
        let key = |id| test_key(KeyKind::State, id);
        store.check_and_set(&key("b"), "b", None).await.unwrap();
        store.increment(&key("d"), 4, None).await.unwrap();
        store.set(&key("f"), "f", None).await.unwrap();
        let first = store
            .scan_keys_by_kind_page(KeyKind::State, None, 1)
            .await
            .unwrap();
        assert_eq!(first.entries, vec![(key("b").canonical(), "b".into())]);
        let cursor = first.next_cursor.unwrap();
        store.delete(&key("b")).await.unwrap();
        // Insertion before the cursor is seen on the next complete traversal;
        // insertion after it is eligible in this traversal.
        store.set(&key("a"), "a", None).await.unwrap();
        store.set(&key("c"), "c", None).await.unwrap();
        let (_, version) = store.get_versioned(&key("d")).await.unwrap().unwrap();
        assert_eq!(
            store
                .compare_and_swap(&key("d"), version, "updated", None)
                .await
                .unwrap(),
            CasResult::Ok
        );
        let (_, version) = store.get_versioned(&key("f")).await.unwrap().unwrap();
        assert!(store.compare_and_delete(&key("f"), version).await.unwrap());
        assert!(matches!(
            store
                .compare_and_swap(&key("missing"), 1, "ghost", None)
                .await
                .unwrap(),
            CasResult::Conflict { .. }
        ));
        store
            .set(&test_key(KeyKind::Counter, "other-kind"), "hidden", None)
            .await
            .unwrap();
        store
            .set(
                &StateKey::new("other", "tenant", KeyKind::State, "z"),
                "other-scope",
                None,
            )
            .await
            .unwrap();
        let page = store
            .scan_keys_page(
                "test-ns",
                "test-tenant",
                KeyKind::State,
                None,
                Some(&cursor),
                10,
            )
            .await
            .unwrap();
        assert_eq!(
            page.entries,
            vec![
                (key("c").canonical(), "c".into()),
                (key("d").canonical(), "updated".into())
            ]
        );
        assert!(page.next_cursor.is_none());
        let page = store
            .scan_keys_by_kind_page(KeyKind::State, None, 10)
            .await
            .unwrap();
        let mut canonical = store.scan_keys_by_kind(KeyKind::State).await.unwrap();
        canonical.sort();
        assert_eq!(page.entries, canonical);
        assert_eq!(page.entries.len(), 4);
    }

    #[tokio::test(start_paused = true)]
    async fn ttl_expiry_via_get() {
        let store = MemoryStateStore::new();
        let key = test_key(KeyKind::State, "ttl-expire");

        store
            .set(&key, "short-lived", Some(Duration::from_secs(5)))
            .await
            .unwrap();

        // Value should be present before TTL elapses.
        let val = store.get(&key).await.unwrap();
        assert_eq!(val.as_deref(), Some("short-lived"));

        // Advance time past TTL.
        tokio::time::advance(Duration::from_secs(6)).await;

        // Lazy eviction: get should return None.
        let val = store.get(&key).await.unwrap();
        assert!(val.is_none(), "value should be expired");
    }

    #[tokio::test(start_paused = true)]
    async fn sweep_expired_removes_unread_ttl_entries() {
        let store = MemoryStateStore::new();

        // A one-shot dedup key with a TTL that nothing ever reads back.
        let transient = test_key(KeyKind::Dedup, "one-shot");
        store
            .set(&transient, "v", Some(Duration::from_secs(60)))
            .await
            .unwrap();
        // A key with no TTL that must survive sweeps forever.
        let permanent = test_key(KeyKind::State, "permanent");
        store.set(&permanent, "keep", None).await.unwrap();

        // Before the TTL elapses the sweep removes nothing.
        assert_eq!(store.sweep_expired(), 0);

        // Advance past the TTL *without ever reading* the transient key, so
        // lazy eviction never had a chance to fire.
        tokio::time::advance(Duration::from_secs(61)).await;

        // The sweep reclaims the expired entry proactively, and a second
        // pass is a no-op. The permanent entry is untouched.
        assert_eq!(store.sweep_expired(), 1);
        assert_eq!(store.sweep_expired(), 0);
        assert_eq!(
            store.get(&permanent).await.unwrap().as_deref(),
            Some("keep"),
            "no-TTL entry must survive sweeps"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn bounded_sweep_resumes_without_exceeding_record_budget() {
        let store = MemoryStateStore::new();
        for index in 0..5 {
            store
                .set(
                    &test_key(KeyKind::Dedup, &format!("bounded-{index}")),
                    "v",
                    Some(Duration::from_secs(1)),
                )
                .await
                .unwrap();
        }
        tokio::time::advance(Duration::from_secs(2)).await;
        let mut cursor = MemoryStateSweepCursor::default();
        let mut removed = 0;
        let mut turns = 0;
        loop {
            let stats = store.sweep_expired_bounded(&mut cursor, 2);
            assert!(stats.examined <= 2);
            removed += stats.removed;
            turns += 1;
            if stats.complete {
                break;
            }
        }
        assert_eq!(removed, 5);
        assert!(turns >= 3);
    }

    #[tokio::test]
    async fn removing_due_entries_reclaims_the_ordered_and_reverse_indexes() {
        let store = MemoryStateStore::new();

        let key = test_key(KeyKind::Chain, "due");
        store.index_timeout(&key, 123).await.unwrap();
        store.index_timeout(&key, 124).await.unwrap();
        store.index_chain_ready(&key, 456).await.unwrap();
        store.index_chain_ready(&key, 457).await.unwrap();
        store.remove_timeout_index(&key).await.unwrap();
        store.remove_chain_ready_index(&key).await.unwrap();

        assert!(
            store.timeout_index.read().unwrap().is_empty(),
            "timeout removal must not retain empty index state"
        );
        assert!(
            store.chain_ready_index.read().unwrap().is_empty(),
            "chain-ready removal must not retain empty index state"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn ttl_check_and_set_after_expiry() {
        let store = MemoryStateStore::new();
        let key = test_key(KeyKind::Dedup, "ttl-cas");

        let created = store
            .check_and_set(&key, "v1", Some(Duration::from_secs(3)))
            .await
            .unwrap();
        assert!(created);

        // Should fail while still alive.
        let created = store.check_and_set(&key, "v2", None).await.unwrap();
        assert!(!created);

        // Advance past TTL.
        tokio::time::advance(Duration::from_secs(4)).await;

        // Should succeed now that the entry has expired.
        let created = store.check_and_set(&key, "v2", None).await.unwrap();
        assert!(created, "should re-create after expiry");

        let val = store.get(&key).await.unwrap();
        assert_eq!(val.as_deref(), Some("v2"));
    }

    #[tokio::test(start_paused = true)]
    async fn ttl_increment_resets_after_expiry() {
        let store = MemoryStateStore::new();
        let key = test_key(KeyKind::Counter, "ttl-counter");

        store
            .increment(&key, 10, Some(Duration::from_secs(2)))
            .await
            .unwrap();

        tokio::time::advance(Duration::from_secs(3)).await;

        // After expiry the counter should restart from zero.
        let val = store.increment(&key, 1, None).await.unwrap();
        assert_eq!(val, 1, "counter should reset after TTL expiry");
    }

    #[tokio::test]
    async fn delete_returns_false_for_missing() {
        let store = MemoryStateStore::new();
        let key = test_key(KeyKind::State, "never-set");
        let existed = store.delete(&key).await.unwrap();
        assert!(!existed);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn check_and_set_is_atomic_under_contention() {
        // 100 concurrent writers race to insert the same key. Exactly
        // one must observe `Ok(true)`; everyone else gets `Ok(false)`.
        // This is the contract the bus handlers (`create_topic`,
        // `create_subscription`, `register_agent`, `create_schema`)
        // depend on for their conflict-detection guarantees.
        let store = std::sync::Arc::new(MemoryStateStore::new());
        let key = test_key(KeyKind::State, "race");
        let n = 100;
        let mut handles = Vec::with_capacity(n);
        for i in 0..n {
            let store = store.clone();
            let key = key.clone();
            handles.push(tokio::spawn(async move {
                store
                    .check_and_set(&key, &format!("v{i}"), None)
                    .await
                    .unwrap()
            }));
        }
        let mut winners = 0;
        for h in handles {
            if h.await.unwrap() {
                winners += 1;
            }
        }
        assert_eq!(winners, 1, "exactly one writer must win the race");
        // The stored value must come from one of the writers (we don't
        // care which); we only assert the key exists.
        let stored = store.get(&key).await.unwrap();
        assert!(stored.is_some(), "key must be present after race");
    }

    #[tokio::test]
    async fn repair_tickets_survive_lost_write_and_acknowledgement_responses() {
        use acteon_state::{
            repair::{RepairQueue, RepairScope},
            testing::faults::{FaultStore, FaultTiming, WriteOperation},
        };
        let store = std::sync::Arc::new(MemoryStateStore::new());
        let faults = FaultStore::new(store.clone());
        let queue = RepairQueue::new("faults").unwrap();
        let scope = RepairScope {
            namespace: "ns".into(),
            tenant: "tenant".into(),
        };
        let record = StateKey::new("ns", "tenant", KeyKind::Chain, "chain");
        let ticket_kind = KeyKind::Custom("repair_faults".into());
        faults
            .fail_next(
                ticket_kind.clone(),
                WriteOperation::CheckAndSet,
                FaultTiming::After,
            )
            .unwrap();
        assert!(queue.enqueue(&faults, record.clone(), 1, 1).await.is_err());
        let page = queue.pending_page(&*store, &scope, None, 8).await.unwrap();
        assert_eq!(
            page.entries.len(),
            1,
            "ticket persisted despite lost response"
        );
        assert_eq!(
            queue.scopes_page(&*store, None, 8).await.unwrap().entries,
            [] as [(String, String); 0]
        );
        let audit = queue.audit_page(&*store, None, 8).await.unwrap();
        assert_eq!(audit.entries.len(), 1);
        assert!(
            queue
                .restore_ticket_scope(&*store, &audit.entries[0].0, &audit.entries[0].1)
                .await
                .unwrap()
        );
        assert_eq!(
            queue
                .scopes_page(&*store, None, 8)
                .await
                .unwrap()
                .entries
                .len(),
            1
        );
        let pending = queue
            .load(&*store, &scope, &page.entries[0].0)
            .await
            .unwrap()
            .unwrap();
        faults
            .fail_next(
                ticket_kind,
                WriteOperation::CompareAndDelete,
                FaultTiming::After,
            )
            .unwrap();
        assert!(queue.acknowledge(&faults, &pending).await.is_err());
        queue.enqueue(&*store, record, 2, 2).await.unwrap();
        assert!(!queue.acknowledge(&*store, &pending).await.unwrap());
        let page = queue.pending_page(&*store, &scope, None, 8).await.unwrap();
        assert_eq!(
            page.entries.len(),
            1,
            "old acknowledgement cannot remove new work"
        );
        let next = queue
            .load(&*store, &scope, &page.entries[0].0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(next.ticket.record_version, 2);
        assert_eq!(faults.consumed(), 2);
    }

    #[tokio::test]
    async fn empty_scope_retirement_cannot_hide_a_concurrent_enqueue_even_after_aba() {
        use acteon_state::{
            repair::{RepairQueue, RepairScope},
            testing::faults::{FaultStore, FaultTiming, WriteOperation},
        };
        for timing in [FaultTiming::Before, FaultTiming::After] {
            let store = std::sync::Arc::new(MemoryStateStore::new());
            let faults = std::sync::Arc::new(FaultStore::new(store.clone()));
            let queue = RepairQueue::new("retirement").unwrap();
            let scope = RepairScope {
                namespace: "ns".into(),
                tenant: "tenant".into(),
            };
            queue.register_scope(&*store, &scope).await.unwrap();
            let resume = faults
                .pause_next(
                    KeyKind::Custom("repair_scopes_retirement".into()),
                    WriteOperation::CompareAndDelete,
                    timing,
                )
                .unwrap();
            let retirement = {
                let faults = faults.clone();
                let queue = queue.clone();
                let scope = scope.clone();
                tokio::spawn(async move { queue.retire_empty_scope(&*faults, &scope).await })
            };
            tokio::time::timeout(Duration::from_secs(5), async {
                while faults.consumed() == 0 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            // Another sweeper can remove the first catalog generation before
            // the writer recreates it at storage revision 1 (the ABA case).
            assert!(queue.retire_empty_scope(&*store, &scope).await.unwrap());
            let record = StateKey::new("ns", "tenant", KeyKind::Chain, "new-work");
            queue.enqueue(&*store, record, 1, 0).await.unwrap();
            resume.send(()).unwrap();
            assert!(!retirement.await.unwrap().unwrap());
            assert_eq!(
                queue
                    .scopes_page(&*store, None, 8)
                    .await
                    .unwrap()
                    .entries
                    .len(),
                1
            );
            let page = queue.pending_page(&*store, &scope, None, 8).await.unwrap();
            assert_eq!(page.entries.len(), 1);
            let pending = queue
                .load(&*store, &scope, &page.entries[0].0)
                .await
                .unwrap()
                .unwrap();
            assert!(queue.acknowledge(&*store, &pending).await.unwrap());
            assert!(queue.retire_empty_scope(&*store, &scope).await.unwrap());
            assert_eq!(
                queue.scopes_page(&*store, None, 8).await.unwrap().entries,
                [] as [(String, String); 0]
            );
        }
    }
}
