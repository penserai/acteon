use std::time::Duration;

use async_trait::async_trait;

use crate::error::StateError;
use crate::key::StateKey;

/// Result of a compare-and-swap operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CasResult {
    /// The swap succeeded and the new version is stored.
    Ok,
    /// The swap failed because the current version didn't match.
    Conflict {
        current_value: Option<String>,
        current_version: u64,
    },
}

/// A stable page of canonical key/value rows. `next_cursor` is an opaque,
/// backend-owned continuation token supplied as `after` on the next request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateScanPage {
    pub entries: Vec<(String, String)>,
    pub next_cursor: Option<String>,
}

/// A page whose backend work is bounded independently of the number of live
/// results. Empty pages can have a continuation (expiry, filtering, or index
/// migration). Consumers must follow the cursor, not the entry count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundedStateScanPage {
    pub entries: Vec<(String, String)>,
    pub next_cursor: Option<String>,
    /// Candidate/index records examined, including expired or absent records
    /// and an optional one-record lookahead. Used to charge repair budgets.
    pub examined: usize,
    /// Backend API operations initiated by this page (zero for memory).
    /// SDK transport retries are excluded.
    pub backend_requests: usize,
    /// True when advancing index discovery instead of returning rows. Such a
    /// page is empty and resumable. Some backends (Redis `SCAN`) accept only a work
    /// hint during migration; examined candidates may exceed `limit`. Schedulers
    /// must also bound page count and elapsed time, and charge the actual count.
    pub index_migration: bool,
}

impl From<BoundedStateScanPage> for StateScanPage {
    fn from(page: BoundedStateScanPage) -> Self {
        Self {
            entries: page.entries,
            next_cursor: page.next_cursor,
        }
    }
}

/// Trait for persisting action state.
///
/// Implementations must be `Send + Sync` and safe for concurrent access.
#[async_trait]
pub trait StateStore: Send + Sync {
    /// Atomically apply a bounded set of exact-value predicates and mutations.
    /// A failed predicate returns false with no effects. Successful puts also
    /// maintain discovery indexes; due hints remain separate. A transport error
    /// can mean the complete commit succeeded (lost acknowledgement), never a
    /// partially applied batch. Callers resolve ambiguity by reading canonical
    /// state or including a unique receipt in the batch. Custom backends must
    /// implement true atomicity; sequential writes/rollback are not a fallback.
    async fn conditional_batch(
        &self,
        _batch: &[crate::ConditionalMutation<'_>],
    ) -> Result<bool, StateError> {
        Err(StateError::Backend(
            "atomic conditional batches are unsupported".into(),
        ))
    }

    /// Read currently indexed **derived hints** with bounded work. This may omit
    /// durable rows when a secondary index is missing or partially rebuilt. Use
    /// only for hint queues backed by an independent canonical repair/audit path;
    /// never use it to list authoritative domain records or infer their absence.
    ///
    /// The default retains the stronger bounded-scan contract. Redis can serve
    /// maintained hints immediately without first scanning unrelated keyspace.
    async fn scan_hint_keys_page(
        &self,
        namespace: &str,
        tenant: &str,
        kind: crate::key::KeyKind,
        after: Option<&str>,
        limit: usize,
    ) -> Result<BoundedStateScanPage, StateError> {
        self.scan_keys_page_bounded(namespace, tenant, kind, None, after, limit)
            .await
    }

    /// Read one page with bounded backend work. Unlike `scan_keys_page`, this
    /// method must never fall back to materializing a full scan. Custom stores
    /// opt in by implementing it; unsupported stores fail explicitly.
    ///
    /// `limit` is a candidate budget in 1..=1000, not a required number of live
    /// results. Native indexes may examine one extra key to determine completion.
    /// Index migration pages explicitly report their different budget semantics.
    /// Cursor order and concurrent-change behavior are backend-specific. A scan
    /// is not a transaction snapshot: inserts before its cursor may require the
    /// next traversal. Cursors must remain usable after their key is deleted.
    async fn scan_keys_page_bounded(
        &self,
        _namespace: &str,
        _tenant: &str,
        _kind: crate::key::KeyKind,
        _prefix: Option<&str>,
        _after: Option<&str>,
        _limit: usize,
    ) -> Result<BoundedStateScanPage, StateError> {
        Err(StateError::Backend(
            "bounded state scans are not supported by this backend".into(),
        ))
    }

    /// Cross-scope equivalent of `scan_keys_page_bounded`. Continuation tokens
    /// are opaque and may describe index migration as well as row traversal.
    async fn scan_keys_by_kind_page_bounded(
        &self,
        _kind: crate::key::KeyKind,
        _after: Option<&str>,
        _limit: usize,
    ) -> Result<BoundedStateScanPage, StateError> {
        Err(StateError::Backend(
            "bounded state scans are not supported by this backend".into(),
        ))
    }

    /// Check if a key exists; if not, set it atomically with an optional TTL.
    /// Returns `true` if the key was newly set, `false` if it already existed.
    async fn check_and_set(
        &self,
        key: &StateKey,
        value: &str,
        ttl: Option<Duration>,
    ) -> Result<bool, StateError>;

    /// Get the value for a key. Returns `None` if not found or expired.
    async fn get(&self, key: &StateKey) -> Result<Option<String>, StateError>;

    /// Get the value and its current version for a key. Used by
    /// optimistic-concurrency callers that follow up with
    /// [`Self::compare_and_swap`]. Returns `None` if not found or
    /// expired. Versions begin at 1 for newly-inserted entries and
    /// increment on each successful `set` / `compare_and_swap`.
    async fn get_versioned(&self, key: &StateKey) -> Result<Option<(String, u64)>, StateError>;

    /// Set a value with an optional TTL, overwriting any previous value.
    async fn set(
        &self,
        key: &StateKey,
        value: &str,
        ttl: Option<Duration>,
    ) -> Result<(), StateError>;

    /// Delete a key. Returns `true` if the key existed.
    async fn delete(&self, key: &StateKey) -> Result<bool, StateError>;

    /// Atomically delete a live entry only when its version matches.
    /// Missing, expired, or changed entries return `false` without mutation.
    /// Implementations must not emulate this with a separate read and delete.
    async fn compare_and_delete(
        &self,
        key: &StateKey,
        expected_version: u64,
    ) -> Result<bool, StateError>;

    /// Atomically delete a live entry only if both its version and raw value
    /// match a previously observed row. Unlike a version-only check, this also
    /// protects a different value recreated after deletion resets the version.
    /// Pass the value returned by `get_versioned`, before decoding/decryption.
    /// Missing, expired, or mismatched entries return `false` without mutation.
    /// Custom stores must implement the final predicate atomically; a separate
    /// read followed by a version-only delete is not a safe fallback.
    async fn compare_and_delete_value(
        &self,
        _key: &StateKey,
        _expected_version: u64,
        _expected_value: &str,
    ) -> Result<bool, StateError> {
        Err(StateError::Backend(
            "atomic value-fenced deletion is unsupported".into(),
        ))
    }

    /// Atomically delete a live target and create a durable receipt only when
    /// target, guard, and any additional fence still match their observed
    /// versions and raw values.
    /// The receipt must be absent or expired; a live receipt conflicts even if
    /// its value matches. This prevents replay from deleting a recreated target.
    /// Success creates receipt version 1 without TTL and removes the target;
    /// guards are unchanged. Conflict returns `false` with no mutations.
    /// A lost acknowledgement is resolved by reading the unique receipt key.
    /// Implementations must commit all effects atomically and validate the
    /// distinct canonical identities. No scan or unbounded retry is needed.
    /// Derived discovery indexes are maintained, but due hints are separate.
    async fn delete_with_receipt(
        &self,
        _request: crate::DeleteWithReceipt<'_>,
    ) -> Result<bool, StateError> {
        Err(StateError::Backend(
            "atomic receipted deletion is unsupported".into(),
        ))
    }

    /// Atomically increment a counter by `delta`. Returns the new value.
    /// Creates the counter at 0 if it doesn't exist before incrementing.
    async fn increment(
        &self,
        key: &StateKey,
        delta: i64,
        ttl: Option<Duration>,
    ) -> Result<i64, StateError>;

    /// Compare-and-swap: update value only if the current version matches.
    /// Missing or expired records conflict, even when expected version is zero.
    /// A successful swap replaces the TTL; `None` clears any prior expiry.
    /// A conflict must leave both the value and its expiry unchanged.
    async fn compare_and_swap(
        &self,
        key: &StateKey,
        expected_version: u64,
        new_value: &str,
        ttl: Option<Duration>,
    ) -> Result<CasResult, StateError>;

    /// Scan keys matching a prefix pattern.
    ///
    /// Returns a list of (key, value) pairs where the key matches the given
    /// namespace, tenant, and kind. The `prefix` parameter filters keys that
    /// start with the given string after the kind prefix.
    ///
    /// Canonical reads must reflect writes committed before the read began.
    /// This also applies to paginated and cross-scope scans: publication
    /// revision fences cannot compensate for eventual-read lag. Concurrent
    /// writes may still interleave across pages; this is not a snapshot API.
    ///
    /// This operation may be expensive on some backends. Use sparingly.
    async fn scan_keys(
        &self,
        namespace: &str,
        tenant: &str,
        kind: crate::key::KeyKind,
        prefix: Option<&str>,
    ) -> Result<Vec<(String, String)>, StateError>;

    /// Read one stable, bounded page in canonical-key order. Backends with an
    /// ordered key index should override this method so work is proportional
    /// to the requested page. The default preserves correctness for custom
    /// stores while they adopt native pagination.
    async fn scan_keys_page(
        &self,
        namespace: &str,
        tenant: &str,
        kind: crate::key::KeyKind,
        prefix: Option<&str>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<StateScanPage, StateError> {
        if !(1..=1_000).contains(&limit) {
            return Err(StateError::Backend("invalid state scan page limit".into()));
        }
        let canonical_prefix = match prefix {
            Some(prefix) => format!("{namespace}:{tenant}:{kind}:{prefix}"),
            None => format!("{namespace}:{tenant}:{kind}:"),
        };
        if after.is_some_and(|cursor| !cursor.starts_with(&canonical_prefix)) {
            return Err(StateError::Backend("invalid state scan page cursor".into()));
        }
        let mut entries = self.scan_keys(namespace, tenant, kind, prefix).await?;
        entries.sort_by(|left, right| left.0.cmp(&right.0));
        if let Some(after) = after {
            entries.retain(|(key, _)| key.as_str() > after);
        }
        let has_more = entries.len() > limit;
        entries.truncate(limit);
        let next_cursor = has_more
            .then(|| entries.last().map(|(key, _)| key.clone()))
            .flatten();
        Ok(StateScanPage {
            entries,
            next_cursor,
        })
    }

    /// Scan all keys of a given kind across all namespaces and tenants.
    ///
    /// Returns a list of (key, value) pairs. The key format is
    /// `{namespace}:{tenant}:{kind}:{identifier}`.
    ///
    /// This operation scans the entire keyspace for the given kind, which
    /// can be expensive. Use sparingly and consider pagination for large datasets.
    async fn scan_keys_by_kind(
        &self,
        kind: crate::key::KeyKind,
    ) -> Result<Vec<(String, String)>, StateError>;

    /// Read one stable, bounded page for a key kind across all namespaces and
    /// tenants. The cursor is opaque to callers. The default preserves
    /// correctness by sorting the existing cross-scope scan; production
    /// backends override it so work is proportional to `limit`.
    async fn scan_keys_by_kind_page(
        &self,
        kind: crate::key::KeyKind,
        after: Option<&str>,
        limit: usize,
    ) -> Result<StateScanPage, StateError> {
        if !(1..=1_000).contains(&limit) {
            return Err(StateError::Backend("invalid state scan page limit".into()));
        }
        let marker = format!(":{kind}:");
        if after.is_some_and(|cursor| !cursor.contains(&marker)) {
            return Err(StateError::Backend("invalid state scan page cursor".into()));
        }
        let mut entries = self.scan_keys_by_kind(kind).await?;
        entries.sort_by(|left, right| left.0.cmp(&right.0));
        if let Some(after) = after {
            entries.retain(|(key, _)| key.as_str() > after);
        }
        let has_more = entries.len() > limit;
        entries.truncate(limit);
        let next_cursor = has_more
            .then(|| entries.last().map(|(key, _)| key.clone()))
            .flatten();
        Ok(StateScanPage {
            entries,
            next_cursor,
        })
    }

    /// Add a key to the timeout index with its expiration timestamp.
    ///
    /// This enables efficient O(log N) queries for expired timeouts instead of
    /// scanning all timeout keys. The `expires_at` is a Unix timestamp in milliseconds.
    async fn index_timeout(&self, key: &StateKey, expires_at_ms: i64) -> Result<(), StateError>;

    /// Remove a key from the timeout index.
    async fn remove_timeout_index(&self, key: &StateKey) -> Result<(), StateError>;

    /// Get all timeout keys that have expired (`expires_at` <= now).
    ///
    /// Returns a list of canonical key strings. This is O(log N + M) where M is
    /// the number of expired keys, compared to O(N) for scanning all timeouts.
    async fn get_expired_timeouts(&self, now_ms: i64) -> Result<Vec<String>, StateError>;

    /// Read a bounded page of maintained due-work hints at a fixed horizon.
    /// Entries contain a canonical key and its indexed deadline in milliseconds.
    /// At most `limit + 1` candidates are examined; implementations may return
    /// an empty resumable page. The opaque cursor is scoped to the backend,
    /// index, and horizon; keep `now_ms` fixed until that traversal completes.
    /// Inserts/reschedules behind a cursor are discovered on the next traversal.
    /// Deleting/rescheduling a Redis continuation boundary may revisit its
    /// deadline bucket. Callers must tolerate duplicates and reload canonical
    /// state before admitting work. This never falls back to a whole-index read.
    /// Request accounting includes bounded pointer validation and stale-row
    /// cleanup: `DynamoDB` uses at most `1 + ceil(limit / 100) + limit` logical
    /// requests, excluding SDK retries; Redis and `PostgreSQL` use one, Memory zero.
    async fn scan_due_page_bounded(
        &self,
        _index: crate::DueIndex,
        _now_ms: i64,
        _after: Option<&str>,
        _limit: usize,
    ) -> Result<BoundedStateScanPage, StateError> {
        Err(StateError::Backend(
            "bounded due-index paging is unsupported".into(),
        ))
    }

    /// Add a chain to the ready index with a `ready_at` timestamp (ms).
    ///
    /// Chains with `ready_at <= now` will be returned by [`StateStore::get_ready_chains`].
    ///
    /// The default implementation stores the timestamp as a
    /// `Custom("chain_ready_at")` key so that [`StateStore::get_ready_chains`] can filter
    /// by time. Backends with native sorted-set support (Memory, Redis) should
    /// override this for O(log N) performance.
    async fn index_chain_ready(&self, key: &StateKey, ready_at_ms: i64) -> Result<(), StateError> {
        let ready_key = StateKey::new(
            key.namespace.clone(),
            key.tenant.clone(),
            crate::key::KeyKind::Custom("chain_ready_at".into()),
            key.id.clone(),
        );
        self.set(&ready_key, &ready_at_ms.to_string(), None).await
    }

    /// Remove a chain from the ready index.
    ///
    /// The default implementation deletes the `Custom("chain_ready_at")` key
    /// written by [`StateStore::index_chain_ready`].
    async fn remove_chain_ready_index(&self, key: &StateKey) -> Result<(), StateError> {
        let ready_key = StateKey::new(
            key.namespace.clone(),
            key.tenant.clone(),
            crate::key::KeyKind::Custom("chain_ready_at".into()),
            key.id.clone(),
        );
        let _ = self.delete(&ready_key).await;
        Ok(())
    }

    /// Get all chains that are ready for advancement (`ready_at <= now_ms`).
    ///
    /// Returns canonical key strings in `PendingChains` format
    /// (`namespace:tenant:pending_chains:chain_id`).
    ///
    /// The default implementation scans `Custom("chain_ready_at")` keys and
    /// filters by the stored timestamp. This is O(N) in the number of pending
    /// chains. Backends with native sorted-set support should override for
    /// O(log N + M) performance.
    async fn get_ready_chains(&self, now_ms: i64) -> Result<Vec<String>, StateError> {
        let entries = self
            .scan_keys_by_kind(crate::key::KeyKind::Custom("chain_ready_at".into()))
            .await?;
        let mut ready = Vec::new();
        for (key, value) in entries {
            let ready_at: i64 = value.parse().unwrap_or(0);
            if ready_at <= now_ms {
                // Convert chain_ready_at key -> pending_chains key:
                // from: namespace:tenant:chain_ready_at:chain_id
                // to:   namespace:tenant:pending_chains:chain_id
                let parts: Vec<&str> = key.splitn(4, ':').collect();
                if parts.len() >= 4 {
                    ready.push(format!(
                        "{}:{}:{}:{}",
                        parts[0],
                        parts[1],
                        crate::key::KeyKind::PendingChains,
                        parts[3]
                    ));
                }
            }
        }
        Ok(ready)
    }
}
