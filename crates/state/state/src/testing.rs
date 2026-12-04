mod bounded_scan;
mod catalog_discovery;
mod deletion;
mod due;
pub mod faults;
mod literal_scan;
mod quota_publication;
mod repair_queue;
mod retention;
mod schedules;
mod template_catalog;
pub use bounded_scan::run_bounded_scan_conformance_tests;

use std::time::Duration;

use crate::error::StateError;
use crate::key::{KeyKind, StateKey};
use crate::lock::DistributedLock;
use crate::store::{CasResult, StateStore};

// DynamoDB persists TTL attributes at whole-second precision. Keep the short
// TTL tests deterministic across backends by allowing one extra second for
// the rounded deadline to pass.
const SHORT_TTL: Duration = Duration::from_secs(1);
const SHORT_TTL_WAIT: Duration = Duration::from_millis(2300);

fn test_key(kind: KeyKind, id: &str) -> StateKey {
    StateKey::new("test-ns", "test-tenant", kind, id)
}

/// Run the full state store conformance test suite.
///
/// Call this from your backend's test module with a fresh store instance.
///
/// # Errors
///
/// Returns an error if any conformance test fails.
pub async fn run_store_conformance_tests(store: &dyn StateStore) -> Result<(), StateError> {
    batch::run(store).await?;
    quota_publication::run(store).await?;
    template_catalog::run(store).await?;
    schedules::run(store).await?;
    retention::run(store).await?;
    catalog_discovery::run(store).await?;
    literal_scan::run(store).await?;
    test_get_missing(store).await?;
    test_set_and_get(store).await?;
    test_check_and_set_new(store).await?;
    test_check_and_set_existing(store).await?;
    test_delete(store).await?;
    test_compare_and_delete(store).await?;
    test_compare_and_delete_value(store).await?;
    deletion::run(store).await?;
    test_increment(store).await?;
    due::run(store).await?;
    test_compare_and_swap(store).await?;
    test_create_then_cas_expiry(store).await?;
    test_ttl_set(store).await?;
    test_scan_by_kind_includes_check_and_set(store).await?;
    test_ordered_scan_pages(store).await?;
    test_cross_scope_scan_pages(store).await?;
    test_set_clears_ttl_on_overwrite(store).await?;
    test_cas_replaces_ttl(store).await?;
    test_timeout_index_reindex_replaces(store).await?;
    test_chain_ready_index_reindex_replaces(store).await?;
    Ok(())
}

async fn test_cross_scope_scan_pages(store: &dyn StateStore) -> Result<(), StateError> {
    let kind = KeyKind::Custom("ordered-cross-scope-page-conformance".into());
    for (namespace, tenant, id) in [
        ("z-ns", "tenant", "a"),
        ("a-ns", "tenant", "b"),
        ("m-ns", "tenant", "c"),
    ] {
        store
            .set(
                &StateKey::new(namespace, tenant, kind.clone(), id),
                id,
                None,
            )
            .await?;
    }
    let mut entries = Vec::new();
    let mut after = None;
    let mut cursors = std::collections::BTreeSet::new();
    loop {
        let page = store
            .scan_keys_by_kind_page(kind.clone(), after.as_deref(), 2)
            .await?;
        assert!(page.entries.len() <= 2);
        entries.extend(page.entries);
        let Some(cursor) = page.next_cursor else {
            break;
        };
        assert!(cursors.insert(cursor.clone()), "cursor must advance");
        after = Some(cursor);
    }
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    assert_eq!(
        entries
            .iter()
            .map(|(_, value)| value.as_str())
            .collect::<Vec<_>>(),
        ["b", "c", "a"]
    );
    Ok(())
}

async fn test_ordered_scan_pages(store: &dyn StateStore) -> Result<(), StateError> {
    let kind = KeyKind::Custom("ordered-page-conformance".into());
    for id in ["c", "a", "d", "b"] {
        store.set(&test_key(kind.clone(), id), id, None).await?;
    }
    let first = store
        .scan_keys_page("test-ns", "test-tenant", kind.clone(), None, None, 2)
        .await?;
    assert_eq!(
        first
            .entries
            .iter()
            .map(|(_, value)| value.as_str())
            .collect::<Vec<_>>(),
        ["a", "b"]
    );
    assert!(first.next_cursor.is_some());
    let second = store
        .scan_keys_page(
            "test-ns",
            "test-tenant",
            kind.clone(),
            None,
            first.next_cursor.as_deref(),
            2,
        )
        .await?;
    assert_eq!(
        second
            .entries
            .iter()
            .map(|(_, value)| value.as_str())
            .collect::<Vec<_>>(),
        ["c", "d"]
    );
    assert!(second.next_cursor.is_none());
    let prefixed = store
        .scan_keys_page("test-ns", "test-tenant", kind, Some("c"), None, 2)
        .await?;
    assert_eq!(prefixed.entries.len(), 1);
    assert_eq!(prefixed.entries[0].1, "c");
    Ok(())
}

async fn test_compare_and_delete(store: &dyn StateStore) -> Result<(), StateError> {
    let key = test_key(KeyKind::State, "conditional-delete");
    assert!(!store.compare_and_delete(&key, 0).await?);
    store.check_and_set(&key, "old", None).await?;
    let (_, old) = store.get_versioned(&key).await?.expect("created record");
    store.set(&key, "new", None).await?;
    assert!(!store.compare_and_delete(&key, old).await?);
    assert_eq!(store.get(&key).await?.as_deref(), Some("new"));
    let (_, version) = store.get_versioned(&key).await?.expect("updated record");
    // A delete and an update of the same version cannot both win.
    let (deleted, updated) = tokio::join!(
        store.compare_and_delete(&key, version),
        store.compare_and_swap(&key, version, "winner", None),
    );
    let deleted = deleted?;
    assert_ne!(deleted, updated? == CasResult::Ok);
    assert_eq!(
        store.get(&key).await?.as_deref(),
        if deleted { None } else { Some("winner") }
    );
    if !deleted {
        assert!(store.compare_and_delete(&key, version + 1).await?);
    }
    assert!(!store.compare_and_delete(&key, version + 1).await?);

    let expiring = test_key(KeyKind::State, "conditional-delete-expiry");
    let other = StateKey::new(
        "test-ns",
        "other-tenant",
        KeyKind::State,
        "conditional-delete-expiry",
    );
    store.set(&expiring, "ephemeral", Some(SHORT_TTL)).await?;
    store.set(&other, "isolated", None).await?;
    let (_, version) = store
        .get_versioned(&expiring)
        .await?
        .expect("expiring record");
    assert!(!store.compare_and_delete(&expiring, version + 1).await?);
    // A conflict must not extend the record's lifetime.
    tokio::time::sleep(SHORT_TTL_WAIT).await;
    assert!(!store.compare_and_delete(&expiring, version).await?);
    assert!(store.get(&expiring).await?.is_none());
    assert_eq!(store.get(&other).await?.as_deref(), Some("isolated"));
    Ok(())
}

async fn test_compare_and_delete_value(store: &dyn StateStore) -> Result<(), StateError> {
    let key = test_key(KeyKind::State, "value-conditional-delete");
    assert!(!store.compare_and_delete_value(&key, 0, "missing").await?);
    assert!(store.check_and_set(&key, "old", None).await?);
    let (old, version) = store.get_versioned(&key).await?.unwrap();
    assert!(
        !store
            .compare_and_delete_value(&key, version, "different")
            .await?
    );
    assert_eq!(store.get(&key).await?.as_deref(), Some("old"));
    assert!(store.delete(&key).await?);
    assert!(store.check_and_set(&key, "recreated", None).await?);
    let (current, restarted) = store.get_versioned(&key).await?.unwrap();
    assert_eq!(version, restarted, "exercise a restarted storage revision");
    assert!(!store.compare_and_delete_value(&key, version, &old).await?);
    assert!(
        !store
            .compare_and_delete_value(&key, version + 1, &current)
            .await?
    );
    assert_eq!(store.get(&key).await?.as_deref(), Some("recreated"));
    let (deleted, updated) = tokio::join!(
        store.compare_and_delete_value(&key, restarted, &current),
        store.compare_and_swap(&key, restarted, "winner", None),
    );
    let deleted = deleted?;
    assert_ne!(deleted, updated? == CasResult::Ok);
    if !deleted {
        assert_eq!(store.get(&key).await?.as_deref(), Some("winner"));
        assert!(
            store
                .compare_and_delete_value(&key, restarted + 1, "winner")
                .await?
        );
    }
    assert!(store.get(&key).await?.is_none());

    // Numeric backends must compare the same raw representation exposed by
    // get_versioned, without treating a different string as numerically equal.
    store.increment(&key, 7, None).await?;
    let (value, revision) = store.get_versioned(&key).await?.unwrap();
    assert_eq!(value, "7");
    assert!(!store.compare_and_delete_value(&key, revision, "07").await?);
    assert!(
        store
            .compare_and_delete_value(&key, revision, &value)
            .await?
    );
    store.set(&key, "", None).await?;
    let (_, revision) = store.get_versioned(&key).await?.unwrap();
    assert!(store.compare_and_delete_value(&key, revision, "").await?);

    store.set(&key, "expiring", Some(SHORT_TTL)).await?;
    let (value, revision) = store.get_versioned(&key).await?.unwrap();
    let other = StateKey::new("test-ns", "other-tenant", KeyKind::State, &key.id);
    store.set(&other, "isolated", None).await?;
    assert!(
        !store
            .compare_and_delete_value(&key, revision, "mismatch")
            .await?
    );
    tokio::time::sleep(SHORT_TTL_WAIT).await;
    assert!(
        !store
            .compare_and_delete_value(&key, revision, &value)
            .await?
    );
    assert!(store.get(&key).await?.is_none());
    assert_eq!(store.get(&other).await?.as_deref(), Some("isolated"));
    Ok(())
}

/// A key written via `check_and_set` must be visible to `scan_keys_by_kind`.
/// On Redis, `check_and_set` stores a plain string while `set` stores a hash;
/// the scan historically issued `HGET` against every matched key and failed
/// the entire scan with `WRONGTYPE` as soon as one `check_and_set` key existed
/// (breaking bus/A2A listing). Memory and Postgres always handled this.
async fn test_scan_by_kind_includes_check_and_set(
    store: &dyn StateStore,
) -> Result<(), StateError> {
    let key = test_key(KeyKind::State, "scan-cas-marker");
    let created = store.check_and_set(&key, "scan-cas-value", None).await?;
    assert!(created, "check_and_set on a fresh key should create it");

    let results = store.scan_keys_by_kind(KeyKind::State).await?;
    assert!(
        results.iter().any(|(_, v)| v == "scan-cas-value"),
        "scan_keys_by_kind must surface a check_and_set-created key, got {results:?}"
    );
    Ok(())
}

/// Overwriting a key that had a TTL with a no-TTL `set` must make it permanent.
/// On Redis, `HSET` preserves the prior expiry, so the value would silently
/// vanish when the original TTL elapsed — diverging from memory/Postgres.
async fn test_set_clears_ttl_on_overwrite(store: &dyn StateStore) -> Result<(), StateError> {
    let key = test_key(KeyKind::State, "ttl-clear-on-overwrite");
    store.set(&key, "ephemeral", Some(SHORT_TTL)).await?;
    // Overwrite without a TTL — this must clear the expiry set above.
    store.set(&key, "permanent", None).await?;
    // Wait past the original TTL; if it wasn't cleared the key is now gone.
    tokio::time::sleep(SHORT_TTL_WAIT).await;
    let val = store.get(&key).await?;
    assert_eq!(
        val.as_deref(),
        Some("permanent"),
        "a no-TTL overwrite must clear the prior TTL (key expired)"
    );
    Ok(())
}

/// Successful CAS replaces TTL, while a conflicting CAS leaves it unchanged.
async fn test_cas_replaces_ttl(store: &dyn StateStore) -> Result<(), StateError> {
    let permanent = test_key(KeyKind::State, "cas-clear-ttl");
    let expires = test_key(KeyKind::State, "cas-retain-ttl-on-conflict");
    for key in [&permanent, &expires] {
        store.set(key, "ephemeral", Some(SHORT_TTL)).await?;
    }
    let (_, version) = store
        .get_versioned(&permanent)
        .await?
        .expect("created value");
    assert_eq!(
        store
            .compare_and_swap(&permanent, version, "permanent", None)
            .await?,
        CasResult::Ok
    );
    let (_, version) = store.get_versioned(&expires).await?.expect("created value");
    assert!(matches!(
        store
            .compare_and_swap(&expires, version + 1, "wrong", None)
            .await?,
        CasResult::Conflict { .. }
    ));
    tokio::time::sleep(SHORT_TTL_WAIT).await;
    assert_eq!(
        store.get(&permanent).await?.as_deref(),
        Some("permanent"),
        "CAS without TTL must clear the prior expiry"
    );
    assert!(
        store.get(&expires).await?.is_none(),
        "conflicting CAS must preserve expiry"
    );
    Ok(())
}

async fn test_get_missing(store: &dyn StateStore) -> Result<(), StateError> {
    let key = test_key(KeyKind::State, "missing");
    let val = store.get(&key).await?;
    assert!(val.is_none(), "get on missing key should return None");
    Ok(())
}

async fn test_set_and_get(store: &dyn StateStore) -> Result<(), StateError> {
    let key = test_key(KeyKind::State, "set-get");
    store.set(&key, "hello", None).await?;
    let val = store.get(&key).await?;
    assert_eq!(val.as_deref(), Some("hello"));
    Ok(())
}

async fn test_check_and_set_new(store: &dyn StateStore) -> Result<(), StateError> {
    let key = test_key(KeyKind::Dedup, "cas-new");
    let created = store.check_and_set(&key, "v1", None).await?;
    assert!(created, "check_and_set on new key should return true");
    let val = store.get(&key).await?;
    assert_eq!(val.as_deref(), Some("v1"));
    Ok(())
}

async fn test_check_and_set_existing(store: &dyn StateStore) -> Result<(), StateError> {
    let key = test_key(KeyKind::Dedup, "cas-existing");
    store.set(&key, "v1", None).await?;
    let created = store.check_and_set(&key, "v2", None).await?;
    assert!(
        !created,
        "check_and_set on existing key should return false"
    );
    let val = store.get(&key).await?;
    assert_eq!(val.as_deref(), Some("v1"), "original value should remain");
    Ok(())
}

async fn test_delete(store: &dyn StateStore) -> Result<(), StateError> {
    let key = test_key(KeyKind::State, "to-delete");
    store.set(&key, "bye", None).await?;
    let existed = store.delete(&key).await?;
    assert!(existed, "delete should return true for existing key");
    let val = store.get(&key).await?;
    assert!(val.is_none(), "get after delete should return None");

    let existed = store.delete(&key).await?;
    assert!(!existed, "delete on missing key should return false");
    Ok(())
}

async fn test_increment(store: &dyn StateStore) -> Result<(), StateError> {
    let key = test_key(KeyKind::Counter, "counter-1");
    let val = store.increment(&key, 1, None).await?;
    assert_eq!(val, 1, "first increment from zero should yield 1");

    let val = store.increment(&key, 5, None).await?;
    assert_eq!(val, 6, "second increment should accumulate");

    let val = store.increment(&key, -2, None).await?;
    assert_eq!(val, 4, "negative delta should decrement");
    assert_eq!(store.get(&key).await?.as_deref(), Some("4"));
    store.set(&key, "10", None).await?;
    assert_eq!(
        store.increment(&key, 2, None).await?,
        12,
        "increment must use an existing value created by set"
    );
    assert_eq!(store.get(&key).await?.as_deref(), Some("12"));
    store.set(&key, "invalid-counter", None).await?;
    assert!(
        store.increment(&key, 1, None).await.is_err(),
        "invalid counters must not silently reset"
    );
    assert_eq!(store.get(&key).await?.as_deref(), Some("invalid-counter"));
    store.set(&key, &i64::MAX.to_string(), None).await?;
    assert!(
        store.increment(&key, 1, None).await.is_err(),
        "overflow must fail"
    );
    assert_eq!(
        store.get(&key).await?,
        Some(i64::MAX.to_string()),
        "failed increment must preserve the previous value"
    );
    let concurrent = test_key(KeyKind::Counter, "counter-concurrent");
    let worker = || async {
        for _ in 0..16 {
            store.increment(&concurrent, 1, None).await?;
        }
        Ok::<_, StateError>(())
    };
    tokio::try_join!(worker(), worker(), worker(), worker())?;
    assert_eq!(
        store.get(&concurrent).await?.as_deref(),
        Some("64"),
        "concurrent increments must not lose updates"
    );
    let (_, version) = store.get_versioned(&concurrent).await?.unwrap();
    assert_eq!(store.increment(&concurrent, 1, None).await?, 65);
    assert!(
        matches!(
            store
                .compare_and_swap(&concurrent, version, "64", Some(Duration::from_secs(60)))
                .await?,
            CasResult::Conflict { .. }
        ),
        "increment must invalidate a stale retention CAS"
    );
    let (value, version) = store.get_versioned(&concurrent).await?.unwrap();
    assert_eq!(value, "65");
    assert_eq!(
        store
            .compare_and_swap(&concurrent, version, &value, Some(Duration::from_secs(60)))
            .await?,
        CasResult::Ok
    );
    assert_eq!(
        store.increment(&concurrent, 1, None).await?,
        66,
        "increment after retention must preserve the counter"
    );
    Ok(())
}

async fn test_compare_and_swap(store: &dyn StateStore) -> Result<(), StateError> {
    let key = test_key(KeyKind::State, "cas-version");

    // Set initial value at version 0 (treated as "create")
    store.set(&key, "initial", None).await?;

    // CAS with wrong version should fail
    let result = store.compare_and_swap(&key, 999, "updated", None).await?;
    assert!(
        matches!(result, CasResult::Conflict { .. }),
        "CAS with wrong version should conflict"
    );

    // CAS with correct version should succeed
    let result = store.compare_and_swap(&key, 1, "updated", None).await?;
    assert_eq!(
        result,
        CasResult::Ok,
        "CAS with correct version should succeed"
    );

    let val = store.get(&key).await?;
    assert_eq!(val.as_deref(), Some("updated"));
    Ok(())
}

/// Create-only records must participate in CAS without surviving terminal TTL
/// or being resurrected by a stale update after their original expiry.
async fn test_create_then_cas_expiry(store: &dyn StateStore) -> Result<(), StateError> {
    let terminal = test_key(KeyKind::State, "create-cas-terminal");
    let expired = test_key(KeyKind::State, "create-cas-expired");
    assert!(store.check_and_set(&terminal, "initial", None).await?);
    assert!(
        store
            .check_and_set(&expired, "initial", Some(SHORT_TTL))
            .await?
    );
    let (_, version) = store.get_versioned(&terminal).await?.expect("created");
    assert!(version > 0, "create-only entries must have a real version");
    let (_, old_version) = store.get_versioned(&expired).await?.expect("created");
    assert_eq!(
        store
            .compare_and_swap(&terminal, version, "done", Some(SHORT_TTL))
            .await?,
        CasResult::Ok
    );
    assert!(matches!(
        store
            .compare_and_swap(&terminal, version, "stale", None)
            .await?,
        CasResult::Conflict { .. }
    ));
    tokio::time::sleep(SHORT_TTL_WAIT).await;
    assert!(
        store.get(&terminal).await?.is_none(),
        "initial representation must not reappear after completion expires"
    );
    assert!(matches!(
        store
            .compare_and_swap(&expired, old_version, "resurrected", None)
            .await?,
        CasResult::Conflict { .. }
    ));
    assert!(store.get(&expired).await?.is_none());
    Ok(())
}

async fn test_ttl_set(store: &dyn StateStore) -> Result<(), StateError> {
    let key = test_key(KeyKind::State, "ttl-test");
    store
        .set(&key, "ephemeral", Some(Duration::from_secs(3600)))
        .await?;
    let val = store.get(&key).await?;
    assert_eq!(val.as_deref(), Some("ephemeral"));
    Ok(())
}

/// Re-indexing a timeout for a key must REPLACE its deadline, not leave a
/// stale duplicate in the old bucket. Redis (`ZADD`) and Postgres (`UPSERT`)
/// do this natively; memory and `DynamoDB` must too, or a re-scheduled
/// recurring/event-timeout fires off-schedule (and the stale entry never
/// drains).
async fn test_timeout_index_reindex_replaces(store: &dyn StateStore) -> Result<(), StateError> {
    let key = test_key(KeyKind::EventTimeout, "reindex");
    let canonical = key.canonical();

    store.index_timeout(&key, 1_000).await?;
    // Re-index forward WITHOUT removing first (the recurring/event re-arm path).
    store.index_timeout(&key, 5_000).await?;

    // The key moved forward: it must NOT still be due at the old time.
    let due_early = store.get_expired_timeouts(2_000).await?;
    assert!(
        !due_early.contains(&canonical),
        "re-indexed timeout key must not linger in its old, earlier bucket",
    );

    // At/after the new deadline it must appear EXACTLY ONCE.
    let due_late = store.get_expired_timeouts(6_000).await?;
    let count = due_late.iter().filter(|k| **k == canonical).count();
    assert_eq!(
        count, 1,
        "re-indexed timeout key must appear exactly once, not duplicated",
    );

    store.remove_timeout_index(&key).await?;
    Ok(())
}

/// Same contract as [`test_timeout_index_reindex_replaces`] for the
/// chain-ready index.
async fn test_chain_ready_index_reindex_replaces(store: &dyn StateStore) -> Result<(), StateError> {
    let key = test_key(KeyKind::PendingChains, "reindex");
    let canonical = key.canonical();

    store.index_chain_ready(&key, 1_000).await?;
    store.index_chain_ready(&key, 5_000).await?;

    let ready_early = store.get_ready_chains(2_000).await?;
    assert!(
        !ready_early.contains(&canonical),
        "re-indexed chain-ready key must not linger in its old, earlier bucket",
    );

    let ready_late = store.get_ready_chains(6_000).await?;
    let count = ready_late.iter().filter(|k| **k == canonical).count();
    assert_eq!(
        count, 1,
        "re-indexed chain-ready key must appear exactly once, not duplicated",
    );

    store.remove_chain_ready_index(&key).await?;
    Ok(())
}

/// Run the full distributed lock conformance test suite.
///
/// # Errors
///
/// Returns an error if any conformance test fails.
pub async fn run_lock_conformance_tests(lock: &dyn DistributedLock) -> Result<(), StateError> {
    test_try_acquire_and_release(lock).await?;
    test_try_acquire_contention(lock).await?;
    test_lock_extend(lock).await?;
    test_lock_is_held(lock).await?;
    Ok(())
}

async fn test_try_acquire_and_release(lock: &dyn DistributedLock) -> Result<(), StateError> {
    let guard = lock
        .try_acquire("test-lock-1", Duration::from_secs(10))
        .await?;
    assert!(guard.is_some(), "should acquire uncontested lock");
    let guard = guard.unwrap();
    guard.release().await?;
    Ok(())
}

async fn test_try_acquire_contention(lock: &dyn DistributedLock) -> Result<(), StateError> {
    let guard = lock
        .try_acquire("test-lock-2", Duration::from_secs(10))
        .await?;
    assert!(guard.is_some());
    let held = guard.unwrap();

    let second = lock
        .try_acquire("test-lock-2", Duration::from_secs(10))
        .await?;
    assert!(
        second.is_none(),
        "second acquire should fail while lock is held"
    );

    held.release().await?;
    Ok(())
}

async fn test_lock_extend(lock: &dyn DistributedLock) -> Result<(), StateError> {
    let guard = lock
        .try_acquire("test-lock-3", Duration::from_secs(5))
        .await?
        .expect("should acquire lock");

    guard.extend(Duration::from_secs(10)).await?;

    let held = guard.is_held().await?;
    assert!(held, "lock should still be held after extend");

    guard.release().await?;
    Ok(())
}

async fn test_lock_is_held(lock: &dyn DistributedLock) -> Result<(), StateError> {
    let guard = lock
        .try_acquire("test-lock-4", Duration::from_secs(10))
        .await?
        .expect("should acquire lock");

    assert!(guard.is_held().await?, "lock should be held");
    guard.release().await?;
    Ok(())
}
mod batch;
