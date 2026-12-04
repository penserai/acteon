use std::sync::Arc;
use std::time::Duration;

use acteon_core::TenantContext;
use acteon_state::{
    BatchChange, BatchCondition, ConditionalMutation, KeyKind, StateError, StateKey, StateStore,
    catalog_index,
    testing::faults::{FaultStore, FaultTiming, ReadOperation, WriteOperation},
};
use acteon_state_memory::MemoryStateStore;

fn scope() -> TenantContext {
    TenantContext::new("ns", "tenant")
}
fn key(id: &str) -> StateKey {
    StateKey::new("_system", "_quotas", KeyKind::Quota, id)
}
fn hint(id: &str, scope: &TenantContext) -> StateKey {
    StateKey::new(
        scope.namespace.as_str(),
        scope.tenant.as_str(),
        KeyKind::Custom("catalog_discovery_v1_quota".into()),
        id,
    )
}
fn raw(id: &str, scope: &TenantContext) -> String {
    serde_json::json!({"id":id,"namespace":scope.namespace,"tenant":scope.tenant}).to_string()
}
async fn create(
    store: &dyn StateStore,
    id: &str,
    scope: &TenantContext,
) -> Result<bool, StateError> {
    catalog_index::commit(
        store,
        &[ConditionalMutation {
            key: &key(id),
            condition: BatchCondition::Absent,
            change: BatchChange::Put(&raw(id, scope)),
        }],
    )
    .await
}
async fn remove(store: &dyn StateStore, id: &str) {
    let (raw, version) = store.get_versioned(&key(id)).await.unwrap().unwrap();
    assert!(
        catalog_index::commit(
            store,
            &[ConditionalMutation {
                key: &key(id),
                condition: BatchCondition::Matches {
                    version,
                    value: &raw
                },
                change: BatchChange::Delete
            }]
        )
        .await
        .unwrap()
    );
}
async fn all(store: &dyn StateStore, scope: &TenantContext) -> Vec<String> {
    let mut result = Vec::new();
    let mut cursor = None;
    for _ in 0..100 {
        let page = catalog_index::page(store, scope, KeyKind::Quota, cursor.as_deref(), 2)
            .await
            .unwrap();
        assert!(page.entries.len() <= 2);
        assert!(page.examined <= 3);
        result.extend(page.entries.into_iter().map(|(key, _)| key));
        cursor = page.next_cursor;
        if cursor.is_none() {
            result.sort();
            return result;
        }
    }
    panic!("migration did not complete");
}

#[tokio::test]
async fn canonical_and_discovery_commit_together_despite_lost_acknowledgements() {
    for timing in [FaultTiming::Before, FaultTiming::After] {
        let store = FaultStore::new(Arc::new(MemoryStateStore::new()));
        store
            .fail_next(KeyKind::Quota, WriteOperation::ConditionalBatch, timing)
            .unwrap();
        assert!(create(&store, "id", &scope()).await.is_err());
        let committed = timing == FaultTiming::After;
        assert_eq!(store.get(&key("id")).await.unwrap().is_some(), committed);
        assert_eq!(
            store.get(&hint("id", &scope())).await.unwrap().is_some(),
            committed
        );
        if !committed {
            assert!(create(&store, "id", &scope()).await.unwrap());
        }
        let (raw, version) = store.get_versioned(&key("id")).await.unwrap().unwrap();
        store
            .fail_next(KeyKind::Quota, WriteOperation::ConditionalBatch, timing)
            .unwrap();
        assert!(
            catalog_index::commit(
                &store,
                &[ConditionalMutation {
                    key: &key("id"),
                    condition: BatchCondition::Matches {
                        version,
                        value: &raw
                    },
                    change: BatchChange::Delete
                }]
            )
            .await
            .is_err()
        );
        assert_eq!(store.get(&key("id")).await.unwrap().is_some(), !committed);
        assert_eq!(
            store.get(&hint("id", &scope())).await.unwrap().is_some(),
            !committed
        );
    }
}

#[tokio::test]
async fn migration_checkpoint_and_hints_recover_after_interruption() {
    for timing in [FaultTiming::Before, FaultTiming::After] {
        let store = FaultStore::new(Arc::new(MemoryStateStore::new()));
        store
            .set(&key("legacy"), &raw("legacy", &scope()), None)
            .await
            .unwrap();
        store
            .fail_next(KeyKind::Migration, WriteOperation::ConditionalBatch, timing)
            .unwrap();
        assert!(
            catalog_index::page(&store, &scope(), KeyKind::Quota, None, 1)
                .await
                .is_err()
        );
        assert_eq!(
            store
                .get(&hint("legacy", &scope()))
                .await
                .unwrap()
                .is_some(),
            timing == FaultTiming::After
        );
        assert_eq!(all(&store, &scope()).await, [key("legacy").canonical()]);
    }
}

#[tokio::test]
async fn stale_migration_cannot_resurrect_deleted_or_reassigned_records() {
    let inner = Arc::new(MemoryStateStore::new());
    inner
        .set(&key("legacy"), &raw("legacy", &scope()), None)
        .await
        .unwrap();
    let store = Arc::new(FaultStore::new(inner.clone()));
    let (reached, resume) = store
        .pause_next_read(
            KeyKind::Quota,
            ReadOperation::GetVersioned,
            FaultTiming::After,
        )
        .unwrap();
    let task = tokio::spawn({
        let store = store.clone();
        async move {
            catalog_index::page(store.as_ref(), &scope(), KeyKind::Quota, None, 2)
                .await
                .unwrap()
        }
    });
    tokio::time::timeout(Duration::from_secs(1), reached)
        .await
        .unwrap()
        .unwrap();
    remove(inner.as_ref(), "legacy").await;
    let other = TenantContext::new("ns", "other");
    assert!(create(inner.as_ref(), "legacy", &other).await.unwrap());
    resume.send(()).unwrap();
    assert!(task.await.unwrap().index_migration);
    assert!(
        inner
            .get(&hint("legacy", &scope()))
            .await
            .unwrap()
            .is_none()
    );
    assert!(all(store.as_ref(), &scope()).await.is_empty());
    assert_eq!(
        all(store.as_ref(), &other).await,
        [key("legacy").canonical()]
    );
}

#[tokio::test]
async fn completed_index_discovers_new_writes_and_continues_after_cursor_deletion() {
    let store = FaultStore::new(Arc::new(MemoryStateStore::new()));
    assert!(all(&store, &scope()).await.is_empty());
    for id in ["a", "b", "c"] {
        assert!(create(&store, id, &scope()).await.unwrap());
    }
    // The foreground path must not fall back to a global full scan.
    store
        .fail_next_read(
            KeyKind::Quota,
            ReadOperation::ScanByKind,
            FaultTiming::Before,
        )
        .unwrap();
    let first = catalog_index::page(&store, &scope(), KeyKind::Quota, None, 1)
        .await
        .unwrap();
    assert_eq!(first.entries[0].0, key("a").canonical());
    remove(&store, "a").await;
    let second = catalog_index::page(
        &store,
        &scope(),
        KeyKind::Quota,
        first.next_cursor.as_deref(),
        1,
    )
    .await
    .unwrap();
    assert_eq!(second.entries[0].0, key("b").canonical());
    assert_eq!(second.examined, 2);
    assert_eq!(store.consumed(), 0);
}

#[tokio::test]
async fn cursor_is_bound_to_scope_and_kind_and_invalid_hints_fail_closed() {
    let store = MemoryStateStore::new();
    let migration = catalog_index::page(&store, &scope(), KeyKind::Quota, None, 1)
        .await
        .unwrap();
    let cursor = migration.next_cursor.as_deref();
    assert!(
        catalog_index::page(
            &store,
            &TenantContext::new("ns", "other"),
            KeyKind::Quota,
            cursor,
            1
        )
        .await
        .is_err()
    );
    assert!(
        catalog_index::page(&store, &scope(), KeyKind::Template, cursor, 1)
            .await
            .is_err()
    );
    for limit in [0, 101] {
        assert!(
            catalog_index::page(&store, &scope(), KeyKind::Quota, None, limit)
                .await
                .is_err()
        );
    }
    assert!(
        catalog_index::page(&store, &scope(), KeyKind::Retention, None, 1)
            .await
            .is_err()
    );
    assert!(
        catalog_index::page(
            &store,
            &scope(),
            KeyKind::Quota,
            Some(&"x".repeat(16_385)),
            1
        )
        .await
        .is_err()
    );
    // A stale hint never substitutes its own data for canonical ownership.
    let other = TenantContext::new("ns", "other");
    assert!(create(&store, "foreign", &other).await.unwrap());
    store
        .set(
            &hint("foreign", &scope()),
            &serde_json::to_string(&key("foreign")).unwrap(),
            None,
        )
        .await
        .unwrap();
    assert!(all(&store, &scope()).await.is_empty());
    store
        .set(&hint("foreign", &scope()), "invalid", None)
        .await
        .unwrap();
    assert!(
        catalog_index::page(&store, &scope(), KeyKind::Quota, None, 1)
            .await
            .is_err()
    );
}

#[tokio::test(start_paused = true)]
async fn deadline_cancels_stalled_reads_without_publishing_progress() {
    let store = FaultStore::new(Arc::new(MemoryStateStore::new()));
    let resume = store
        .pause_next(
            KeyKind::Migration,
            WriteOperation::ConditionalBatch,
            FaultTiming::Before,
        )
        .unwrap();
    assert!(matches!(
        catalog_index::page(&store, &scope(), KeyKind::Quota, None, 1).await,
        Err(StateError::Timeout(_))
    ));
    drop(resume);
    let retry = catalog_index::page(&store, &scope(), KeyKind::Quota, None, 1)
        .await
        .unwrap();
    assert!(retry.index_migration);
    assert!(all(&store, &scope()).await.is_empty());
}
