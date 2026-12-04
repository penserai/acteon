use acteon_core::RetentionPolicy;
use acteon_state::{
    KeyKind, StateKey, StateStore, retention,
    testing::faults::{FaultStore, FaultTiming, WriteOperation},
};
use acteon_state_memory::MemoryStateStore;
use chrono::Utc;
use std::sync::Arc;

fn policy(id: &str) -> RetentionPolicy {
    serde_json::from_value(serde_json::json!({"id":id,"namespace":"ns","tenant":"tenant","created_at":Utc::now(),"updated_at":Utc::now()})).unwrap()
}
fn hint(id: &str) -> StateKey {
    StateKey::new(
        "ns",
        "tenant",
        KeyKind::Custom("catalog_discovery_v1_retention".into()),
        id,
    )
}
async fn present(store: &dyn StateStore, id: &str, expected: bool) {
    assert_eq!(
        store
            .get(&retention::policy_key(id))
            .await
            .unwrap()
            .is_some(),
        expected
    );
    assert_eq!(
        store
            .get(&retention::index_key("ns", "tenant"))
            .await
            .unwrap()
            .is_some(),
        expected
    );
    assert_eq!(store.get(&hint(id)).await.unwrap().is_some(), expected);
}

#[tokio::test]
async fn interruption_never_splits_retention_records_pointers_and_discovery() {
    for timing in [FaultTiming::Before, FaultTiming::After] {
        let store = FaultStore::new(Arc::new(MemoryStateStore::new()));
        store
            .fail_next(KeyKind::Retention, WriteOperation::ConditionalBatch, timing)
            .unwrap();
        assert!(retention::create(&store, &policy("one")).await.is_err());
        let committed = timing == FaultTiming::After;
        present(&store, "one", committed).await;
        if !committed {
            retention::create(&store, &policy("one")).await.unwrap();
        }
        let observed = retention::load(&store, "one").await.unwrap().unwrap();
        store
            .fail_next(KeyKind::Retention, WriteOperation::ConditionalBatch, timing)
            .unwrap();
        assert!(retention::delete_observed(&store, &observed).await.is_err());
        present(&store, "one", !committed).await;
    }
}

#[tokio::test]
async fn concurrent_creators_cannot_leave_an_unindexed_policy() {
    let store = MemoryStateStore::new();
    let first = policy("first");
    let second = policy("second");
    let (a, b) = tokio::join!(
        retention::create(&store, &first),
        retention::create(&store, &second)
    );
    assert_ne!(a.is_ok(), b.is_ok());
    let winner = if a.is_ok() { "first" } else { "second" };
    assert_eq!(
        store
            .get(&retention::index_key("ns", "tenant"))
            .await
            .unwrap()
            .as_deref(),
        Some(winner)
    );
    assert_eq!(
        store
            .get(&retention::policy_key("first"))
            .await
            .unwrap()
            .is_some(),
        a.is_ok()
    );
    assert_eq!(
        store.get(&hint("second")).await.unwrap().is_some(),
        b.is_ok()
    );
}

#[tokio::test]
async fn stale_mutations_cannot_overwrite_or_delete_a_recreated_foreign_identity() {
    let store = MemoryStateStore::new();
    let original = policy("id");
    retention::create(&store, &original).await.unwrap();
    let old = retention::load(&store, "id").await.unwrap().unwrap();
    assert!(retention::delete_observed(&store, &old).await.unwrap());
    let mut foreign = original.clone();
    foreign.tenant = "foreign".into();
    retention::create(&store, &foreign).await.unwrap();
    assert!(
        !retention::replace_observed(&store, &old, &original)
            .await
            .unwrap()
    );
    assert!(!retention::delete_observed(&store, &old).await.unwrap());
    assert_eq!(
        retention::load(&store, "id")
            .await
            .unwrap()
            .unwrap()
            .value()
            .tenant,
        "foreign"
    );
    assert!(
        store
            .get(&retention::index_key("ns", "tenant"))
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn legacy_orphans_can_repair_missing_pointers_but_cannot_erase_another_policy() {
    let store = MemoryStateStore::new();
    let orphan = policy("orphan");
    store
        .set(
            &retention::policy_key("orphan"),
            &serde_json::to_string(&orphan).unwrap(),
            None,
        )
        .await
        .unwrap();
    let observed = retention::load(&store, "orphan").await.unwrap().unwrap();
    assert!(
        retention::replace_observed(&store, &observed, &orphan)
            .await
            .unwrap()
    );
    present(&store, "orphan", true).await;
    // Model a duplicate left behind by a pre-atomic writer.
    let duplicate = policy("duplicate");
    store
        .set(
            &retention::policy_key("duplicate"),
            &serde_json::to_string(&duplicate).unwrap(),
            None,
        )
        .await
        .unwrap();
    let duplicate_observed = retention::load(&store, "duplicate").await.unwrap().unwrap();
    assert!(matches!(
        retention::replace_observed(&store, &duplicate_observed, &duplicate).await,
        Err(retention::RetentionError::Conflict(_))
    ));
    assert!(
        retention::delete_observed(&store, &duplicate_observed)
            .await
            .unwrap()
    );
    present(&store, "orphan", true).await;
    assert_eq!(
        store
            .get(&retention::index_key("ns", "tenant"))
            .await
            .unwrap()
            .as_deref(),
        Some("orphan")
    );
}

#[tokio::test]
async fn invalid_mutations_preserve_current_authority() {
    let store = MemoryStateStore::new();
    let mut record = policy("id");
    record.namespace = "ns:alias".into();
    assert!(matches!(
        retention::create(&store, &record).await,
        Err(retention::RetentionError::Invalid(_))
    ));
    let original = policy("id");
    retention::create(&store, &original).await.unwrap();
    let observed = retention::load(&store, "id").await.unwrap().unwrap();
    let mut invalid = original.clone();
    invalid.timeline_ttl_seconds = Some(0);
    assert!(
        retention::replace_observed(&store, &observed, &invalid)
            .await
            .is_err()
    );
    invalid = original;
    invalid.tenant = "other".into();
    assert!(
        retention::replace_observed(&store, &observed, &invalid)
            .await
            .is_err()
    );
    present(&store, "id", true).await;
}
