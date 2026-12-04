use std::sync::Arc;
use std::time::Duration;

use acteon_core::RetentionPolicy;
use acteon_state::{
    KeyKind, StateStore, retention,
    testing::faults::{FaultStore, FaultTiming, ReadOperation, WriteOperation},
};
use acteon_state_memory::{MemoryDistributedLock, MemoryStateStore};

use crate::{Gateway, GatewayBuilder};

fn policy(id: &str, hold: bool) -> RetentionPolicy {
    serde_json::from_value(serde_json::json!({"id":id,"namespace":"ns","tenant":"tenant","compliance_hold":hold,"audit_ttl_seconds":120,"created_at":chrono::Utc::now(),"updated_at":chrono::Utc::now()})).unwrap()
}
fn gateway(store: Arc<dyn StateStore>) -> Arc<Gateway> {
    Arc::new(
        GatewayBuilder::new()
            .state(store)
            .lock(Arc::new(MemoryDistributedLock::new()))
            .audit_ttl_seconds(60)
            .build()
            .unwrap(),
    )
}
async fn replace(store: &dyn StateStore, id: &str, hold: bool) {
    let observed = retention::load(store, id).await.unwrap().unwrap();
    let mut value = observed.value().clone();
    value.compliance_hold = hold;
    assert!(
        retention::replace_observed(store, &observed, &value)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn every_replica_observes_durable_hold_update_deletion_and_recreation() {
    let store = Arc::new(MemoryStateStore::new());
    let first = gateway(store.clone());
    let second = gateway(store.clone());
    assert_eq!(first.effective_audit_ttl("ns", "tenant").await, Some(60));
    retention::create(store.as_ref(), &policy("one", false))
        .await
        .unwrap();
    assert_eq!(first.effective_audit_ttl("ns", "tenant").await, Some(120));
    assert_eq!(second.effective_audit_ttl("ns", "tenant").await, Some(120));
    replace(store.as_ref(), "one", true).await;
    assert_eq!(first.effective_audit_ttl("ns", "tenant").await, None);
    assert_eq!(second.effective_audit_ttl("ns", "tenant").await, None);
    let old = retention::load(store.as_ref(), "one")
        .await
        .unwrap()
        .unwrap();
    assert!(
        retention::delete_observed(store.as_ref(), &old)
            .await
            .unwrap()
    );
    assert_eq!(first.effective_audit_ttl("ns", "tenant").await, Some(60));
    retention::create(store.as_ref(), &policy("one", true))
        .await
        .unwrap();
    assert_eq!(second.effective_audit_ttl("ns", "tenant").await, None);
    assert!(
        first.retention_policies().is_empty(),
        "durable observations are never embedded overrides"
    );
}

#[tokio::test]
async fn scope_revision_fences_a_hold_change_and_delete_recreate_aba_during_read() {
    for recreate in [false, true] {
        let inner = Arc::new(MemoryStateStore::new());
        retention::create(inner.as_ref(), &policy("one", false))
            .await
            .unwrap();
        let store = Arc::new(FaultStore::new(inner.clone()));
        let gateway = gateway(store.clone());
        assert_eq!(gateway.effective_audit_ttl("ns", "tenant").await, Some(120));
        let (reached, resume) = store
            .pause_next_read(KeyKind::Retention, ReadOperation::Get, FaultTiming::After)
            .unwrap();
        let pending = tokio::spawn({
            let gateway = gateway.clone();
            async move { gateway.effective_audit_ttl("ns", "tenant").await }
        });
        tokio::time::timeout(Duration::from_secs(5), reached)
            .await
            .unwrap()
            .unwrap();
        if recreate {
            let observed = retention::load(inner.as_ref(), "one")
                .await
                .unwrap()
                .unwrap();
            assert!(
                retention::delete_observed(inner.as_ref(), &observed)
                    .await
                    .unwrap()
            );
            retention::create(inner.as_ref(), &policy("one", true))
                .await
                .unwrap();
        } else {
            replace(inner.as_ref(), "one", true).await;
        }
        resume.send(()).unwrap();
        assert_eq!(pending.await.unwrap(), None);
    }
}

#[tokio::test]
async fn lost_mutation_acknowledgement_cannot_leave_obsolete_audit_authority() {
    let store = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
    retention::create(store.as_ref(), &policy("one", false))
        .await
        .unwrap();
    let gateway = gateway(store.clone());
    assert_eq!(gateway.effective_audit_ttl("ns", "tenant").await, Some(120));
    let observed = retention::load(store.as_ref(), "one")
        .await
        .unwrap()
        .unwrap();
    let mut changed = observed.value().clone();
    changed.compliance_hold = true;
    store
        .fail_next(
            KeyKind::Retention,
            WriteOperation::ConditionalBatch,
            FaultTiming::After,
        )
        .unwrap();
    assert!(
        retention::replace_observed(store.as_ref(), &observed, &changed)
            .await
            .is_err()
    );
    assert_eq!(gateway.effective_audit_ttl("ns", "tenant").await, None);
}

#[tokio::test]
async fn embedded_overrides_survive_remote_mutations_and_fence_inflight_reads() {
    let inner = Arc::new(MemoryStateStore::new());
    retention::create(inner.as_ref(), &policy("remote", false))
        .await
        .unwrap();
    let store = Arc::new(FaultStore::new(inner.clone()));
    let gateway = gateway(store.clone());
    assert_eq!(gateway.effective_audit_ttl("ns", "tenant").await, Some(120));
    let (reached, resume) = store
        .pause_next_read(KeyKind::Retention, ReadOperation::Get, FaultTiming::After)
        .unwrap();
    let pending = tokio::spawn({
        let gateway = gateway.clone();
        async move { gateway.effective_audit_ttl("ns", "tenant").await }
    });
    reached.await.unwrap();
    let mut local = policy("local", false);
    local.audit_ttl_seconds = Some(240);
    gateway.set_retention_policy(local);
    resume.send(()).unwrap();
    assert_eq!(pending.await.unwrap(), Some(240));
    replace(inner.as_ref(), "remote", true).await;
    assert_eq!(gateway.effective_audit_ttl("ns", "tenant").await, Some(240));
    assert!(
        gateway
            .remove_retention_policy_by_id("ns", "tenant", "remote")
            .is_none()
    );
    assert_eq!(gateway.retention_policies()["ns:tenant"].id, "local");
    gateway.remove_retention_policy("ns", "tenant");
    assert_eq!(gateway.effective_audit_ttl("ns", "tenant").await, None);
}

#[tokio::test(start_paused = true)]
async fn failed_or_stalled_authority_never_falls_back_to_a_short_expiry() {
    let store = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
    let gateway = gateway(store.clone());
    let kind = retention::revision_key("ns", "tenant").kind;
    store
        .fail_next_read(
            kind.clone(),
            ReadOperation::GetVersioned,
            FaultTiming::Before,
        )
        .unwrap();
    assert_eq!(gateway.effective_audit_ttl("ns", "tenant").await, None);
    let (reached, resume) = store
        .pause_next_read(kind, ReadOperation::GetVersioned, FaultTiming::Before)
        .unwrap();
    let pending = tokio::spawn({
        let gateway = gateway.clone();
        async move { gateway.effective_audit_ttl("ns", "tenant").await }
    });
    reached.await.unwrap();
    tokio::time::advance(Duration::from_secs(2)).await;
    assert_eq!(pending.await.unwrap(), None);
    drop(resume);
    assert_eq!(gateway.effective_audit_ttl("ns", "tenant").await, Some(60));
}

#[tokio::test]
async fn legacy_orphans_migration_and_duplicates_cannot_silently_shorten_retention() {
    let store = Arc::new(MemoryStateStore::new());
    // Orphan has no enforcement pointer or discovery hint.
    store
        .set(
            &retention::policy_key("orphan"),
            &serde_json::to_string(&policy("orphan", true)).unwrap(),
            None,
        )
        .await
        .unwrap();
    let gateway = gateway(store.clone());
    assert_eq!(gateway.effective_audit_ttl("ns", "tenant").await, None);
    let mut duplicate = policy("duplicate", false);
    duplicate.audit_ttl_seconds = Some(1);
    // A modern writer can index a legacy duplicate, but the reader must not
    // choose the shorter policy merely because its pointer is present.
    retention::create(store.as_ref(), &duplicate).await.unwrap();
    assert!(
        retention::load_scope(store.as_ref(), "ns", "tenant")
            .await
            .is_err()
    );
    assert_eq!(gateway.effective_audit_ttl("ns", "tenant").await, None);
}
