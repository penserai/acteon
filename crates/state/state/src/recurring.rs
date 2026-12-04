//! Pending-recurring index maintenance with a durable active-count counter.
//!
//! The `recurring_active` gauge used to be refreshed every background tick by
//! a full `scan_keys_by_kind(PendingRecurring)` — on `DynamoDB` an unbounded
//! full-table `Scan` whose RCU cost scales with the *entire* keyspace, not the
//! recurring workload (issue #118). To avoid that per-tick scan, every mutation
//! of the pending-recurring index goes through the helpers here, which keep a
//! single globally-shared durable counter in sync. The worker then refreshes
//! the gauge from an O(1) read of that counter, reconciling against a full
//! scan only occasionally to self-heal drift.
//!
//! The counter is maintained by *set-membership transitions*, not by raw
//! operation counts:
//! - [`set_pending_recurring`] bumps the counter `+1` only when the entry was
//!   newly added (absent → present), detected with one O(1) `get`. Re-arming an
//!   already-pending entry to its next occurrence leaves the count unchanged.
//! - [`remove_pending_recurring`] decrements `-1` only when the entry actually
//!   existed (present → absent), using the boolean returned by `delete`.
//!
//! Applied uniformly at every site that touches the index (server CRUD, the
//! post-dispatch consumer, and the worker's re-arm/drop paths), this stays
//! correct even across the worker→consumer double-mutation of the same key
//! around a single dispatch. Counter bumps are best-effort: a failed bump (or a
//! crash between the index write and the bump) self-heals on the next
//! reconciliation scan, so it never fails the underlying index operation.

use crate::batch::{BatchChange, BatchCondition, ConditionalMutation};
use crate::key::{KeyKind, StateKey};
use crate::{StateError, StateStore};

/// Maximum CAS retry attempts for atomic recurring mutations.
const MAX_CAS_ATTEMPTS: usize = 8;
/// Page size for bounded legacy definition counting when bootstrapping
/// a scope's recurring action counter.
const LEGACY_COUNT_PAGE_SIZE: usize = 100;
/// Hard ceiling on legacy bootstrap pages so an adversarial or huge legacy
/// scope cannot cause an unbounded scan during admission.
const LEGACY_COUNT_MAX_PAGES: usize = 50;

/// Canonical key for the per-scope recurring definition counter.
///
/// Stored under a dedicated custom kind so it is never returned by
/// `KeyKind::RecurringAction` scans.
#[must_use]
pub fn recurring_scope_count_key(namespace: &str, tenant: &str) -> StateKey {
    StateKey::new(
        namespace,
        tenant,
        KeyKind::Custom("recurring_scope_count".to_owned()),
        "count",
    )
}

/// Outcome of an atomic recurring action creation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateRecurringOutcome {
    /// Definition, scope counter, and optional pending index committed atomically.
    Created,
    /// The scope has already reached `max_actions`.
    LimitReached,
    /// Concurrent mutations prevented committing within the retry budget.
    Conflict,
}

/// Returns true if a canonical `RecurringAction` key belongs to a transient
/// worker claim lease (`{id}:claim`) rather than a persisted definition.
#[must_use]
pub fn is_recurring_claim_key(canonical_key: &str) -> bool {
    canonical_key.ends_with(":claim")
}

/// Count existing non-claim `RecurringAction` definitions in `(namespace, tenant)`
/// using bounded pages, stopping early once `limit` definitions are observed.
async fn count_legacy_definitions_bounded(
    state: &dyn StateStore,
    namespace: &str,
    tenant: &str,
    stop_at: usize,
) -> Result<usize, StateError> {
    let mut count = 0usize;
    let mut cursor: Option<String> = None;
    for _ in 0..LEGACY_COUNT_MAX_PAGES {
        let page = state
            .scan_keys_page_bounded(
                namespace,
                tenant,
                KeyKind::RecurringAction,
                None,
                cursor.as_deref(),
                LEGACY_COUNT_PAGE_SIZE,
            )
            .await?;
        for (key, _) in &page.entries {
            if !is_recurring_claim_key(key) {
                count += 1;
                if count >= stop_at {
                    return Ok(count);
                }
            }
        }
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    Ok(count)
}

/// Atomically enforce `max_actions`, persist the recurring definition, increment
/// the per-scope counter, and optionally insert the `PendingRecurring` index
/// entry in one conditional batch.
///
/// When the per-scope counter is absent (legacy deployment), bootstraps it from
/// a bounded count of existing non-claim `RecurringAction` records.
pub async fn create_recurring_atomic(
    state: &dyn StateStore,
    namespace: &str,
    tenant: &str,
    id: &str,
    encoded_definition: &str,
    next_ms: Option<i64>,
    max_actions: usize,
) -> Result<CreateRecurringOutcome, StateError> {
    if max_actions == 0 {
        return Ok(CreateRecurringOutcome::LimitReached);
    }

    let count_key = recurring_scope_count_key(namespace, tenant);
    let def_key = StateKey::new(namespace, tenant, KeyKind::RecurringAction, id);
    let pending_key = StateKey::new(namespace, tenant, KeyKind::PendingRecurring, id);
    let next_ms_str = next_ms.map(|ms| ms.to_string());

    for _ in 0..MAX_CAS_ATTEMPTS {
        let count_obs = state.get_versioned(&count_key).await?;
        let (count_cond, new_count_str) = if let Some((value, version)) = &count_obs {
            let current: usize = value
                .parse()
                .map_err(|_| StateError::Serialization("corrupted recurring_scope_count".into()))?;
            if current >= max_actions {
                return Ok(CreateRecurringOutcome::LimitReached);
            }
            (
                BatchCondition::Matches {
                    version: *version,
                    value,
                },
                (current + 1).to_string(),
            )
        } else {
            let legacy_count =
                count_legacy_definitions_bounded(state, namespace, tenant, max_actions).await?;
            if legacy_count >= max_actions {
                return Ok(CreateRecurringOutcome::LimitReached);
            }
            (BatchCondition::Absent, (legacy_count + 1).to_string())
        };

        let mut batch = vec![
            ConditionalMutation {
                key: &count_key,
                condition: count_cond,
                change: BatchChange::Put(&new_count_str),
            },
            ConditionalMutation {
                key: &def_key,
                condition: BatchCondition::Absent,
                change: BatchChange::Put(encoded_definition),
            },
        ];
        if let Some(ref ms_str) = next_ms_str {
            batch.push(ConditionalMutation {
                key: &pending_key,
                condition: BatchCondition::Absent,
                change: BatchChange::Put(ms_str),
            });
        }

        if state.conditional_batch(&batch).await? {
            if let Some(ms) = next_ms {
                let _ = state.index_timeout(&pending_key, ms).await;
                let _ = state
                    .increment(&recurring_active_counter_key(), 1, None)
                    .await;
            }
            return Ok(CreateRecurringOutcome::Created);
        }
    }

    Ok(CreateRecurringOutcome::Conflict)
}

/// Atomically delete a recurring definition, decrement the per-scope counter
/// (if present), and remove any `PendingRecurring` index entry.
///
/// Returns `Ok(true)` if the definition existed and was deleted, or `Ok(false)`
/// if it did not exist.
pub async fn delete_recurring_atomic(
    state: &dyn StateStore,
    namespace: &str,
    tenant: &str,
    id: &str,
) -> Result<bool, StateError> {
    let count_key = recurring_scope_count_key(namespace, tenant);
    let def_key = StateKey::new(namespace, tenant, KeyKind::RecurringAction, id);
    let pending_key = StateKey::new(namespace, tenant, KeyKind::PendingRecurring, id);

    for _ in 0..MAX_CAS_ATTEMPTS {
        let Some((def_val, def_ver)) = state.get_versioned(&def_key).await? else {
            return Ok(false);
        };
        let count_obs = state.get_versioned(&count_key).await?;
        let pending_obs = state.get_versioned(&pending_key).await?;

        let new_count_str = match &count_obs {
            Some((val, _)) => {
                let current: usize = val.parse().unwrap_or(0);
                Some(current.saturating_sub(1).to_string())
            }
            None => None,
        };

        let mut batch = vec![ConditionalMutation {
            key: &def_key,
            condition: BatchCondition::Matches {
                version: def_ver,
                value: &def_val,
            },
            change: BatchChange::Delete,
        }];
        if let (Some((c_val, c_ver)), Some(new_str)) = (&count_obs, &new_count_str) {
            batch.push(ConditionalMutation {
                key: &count_key,
                condition: BatchCondition::Matches {
                    version: *c_ver,
                    value: c_val,
                },
                change: BatchChange::Put(new_str),
            });
        }
        if let Some((p_val, p_ver)) = &pending_obs {
            batch.push(ConditionalMutation {
                key: &pending_key,
                condition: BatchCondition::Matches {
                    version: *p_ver,
                    value: p_val,
                },
                change: BatchChange::Delete,
            });
        }

        if state.conditional_batch(&batch).await? {
            if pending_obs.is_some() {
                let _ = state.remove_timeout_index(&pending_key).await;
                let _ = state
                    .increment(&recurring_active_counter_key(), -1, None)
                    .await;
            }
            return Ok(true);
        }
    }

    Err(StateError::Backend(
        "concurrent modification prevented deleting recurring action".into(),
    ))
}

/// Update an existing recurring definition only if its observed `(version, value)`
/// still matches. Prevents background/post-dispatch writers from resurrecting a
/// concurrently deleted definition.
pub async fn update_recurring_if_present(
    state: &dyn StateStore,
    def_key: &StateKey,
    expected_version: u64,
    expected_value: &str,
    new_value: &str,
) -> Result<bool, StateError> {
    let batch = [ConditionalMutation {
        key: def_key,
        condition: BatchCondition::Matches {
            version: expected_version,
            value: expected_value,
        },
        change: BatchChange::Put(new_value),
    }];
    state.conditional_batch(&batch).await
}

/// Canonical key for the durable, globally-shared counter that tracks the
/// number of active `PendingRecurring` index entries across all namespaces and
/// tenants. The fixed `_system`/`_global` addressing keeps it outside any real
/// tenant keyspace and outside the `PendingRecurring` kind, so it is never
/// counted by `scan_keys_by_kind(PendingRecurring)`.
#[must_use]
pub fn recurring_active_counter_key() -> StateKey {
    StateKey::new(
        "_system",
        "_global",
        KeyKind::Custom("recurring_active_count".to_owned()),
        "all",
    )
}

/// Add or re-arm a `PendingRecurring` index entry at `next_ms`, keeping the
/// durable active-count counter in sync. Increments the counter only on a true
/// insertion (absent → present). See the module docs for the rationale.
///
/// # Errors
/// Returns the underlying [`StateError`] if the `set` or timeout-index write
/// fails. The counter bump is best-effort and never surfaces as an error.
pub async fn set_pending_recurring(
    state: &dyn StateStore,
    pending_key: &StateKey,
    next_ms: i64,
) -> Result<(), StateError> {
    let was_absent = state.get(pending_key).await?.is_none();
    state.set(pending_key, &next_ms.to_string(), None).await?;
    state.index_timeout(pending_key, next_ms).await?;
    if was_absent {
        let _ = state
            .increment(&recurring_active_counter_key(), 1, None)
            .await;
    }
    Ok(())
}

/// Remove a `PendingRecurring` index entry, keeping the durable active-count
/// counter in sync. Decrements the counter only when the entry actually existed
/// (present → absent), using `delete`'s returned boolean.
///
/// # Errors
/// Returns the underlying [`StateError`] if the `delete` fails. The
/// timeout-index removal and counter bump are best-effort.
pub async fn remove_pending_recurring(
    state: &dyn StateStore,
    pending_key: &StateKey,
) -> Result<(), StateError> {
    let existed = state.delete(pending_key).await?;
    let _ = state.remove_timeout_index(pending_key).await;
    if existed {
        let _ = state
            .increment(&recurring_active_counter_key(), -1, None)
            .await;
    }
    Ok(())
}

// Unit/integration tests for these helpers live in `acteon-gateway`
// (crates/gateway/src/background/mod.rs), which has access to a concrete
// `MemoryStateStore`. `acteon-state` cannot depend on `acteon-state-memory`
// here without a build cycle.
