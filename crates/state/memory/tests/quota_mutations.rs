use std::collections::HashMap;
use std::sync::Arc;

use acteon_core::{OverageBehavior, QuotaPolicy, QuotaWindow};
use acteon_state::quotas;
use acteon_state::testing::faults::{FaultStore, FaultTiming, ReadOperation, WriteOperation};
use acteon_state::{KeyKind, StateStore};
use acteon_state_memory::MemoryStateStore;
use chrono::Utc;

fn policy(id: &str) -> QuotaPolicy {
    let now = Utc::now();
    QuotaPolicy {
        id: id.into(),
        namespace: "ns".into(),
        tenant: "tenant".into(),
        provider: None,
        principal: None,
        per_principal: false,
        max_actions: 10,
        window: QuotaWindow::Daily,
        overage_behavior: OverageBehavior::Block,
        enabled: true,
        created_at: now,
        updated_at: now,
        description: None,
        labels: HashMap::new(),
    }
}

#[tokio::test]
async fn interrupted_creation_and_deletion_never_split_canonical_and_index() {
    for timing in [FaultTiming::Before, FaultTiming::After] {
        let inner = Arc::new(MemoryStateStore::new());
        let store = FaultStore::new(inner.clone());
        let policy = policy("policy");
        store
            .fail_next(KeyKind::Quota, WriteOperation::ConditionalBatch, timing)
            .unwrap();
        assert!(quotas::create(&store, &policy).await.is_err());
        let live = quotas::load(inner.as_ref(), &policy.id)
            .await
            .unwrap()
            .is_some();
        let indexed = quotas::read_index(inner.as_ref(), &quotas::index_key("ns", "tenant"))
            .await
            .unwrap()
            .contains(&policy.id);
        assert_eq!(live, timing == FaultTiming::After);
        assert_eq!(live, indexed);
        if !live {
            quotas::create(&store, &policy).await.unwrap();
        }
        store
            .fail_next(KeyKind::Quota, WriteOperation::ConditionalBatch, timing)
            .unwrap();
        assert!(
            quotas::delete_canonical(&store, &policy.id, "ns", "tenant", None)
                .await
                .is_err()
        );
        let live = quotas::load(inner.as_ref(), &policy.id)
            .await
            .unwrap()
            .is_some();
        let indexed = quotas::read_index(inner.as_ref(), &quotas::index_key("ns", "tenant"))
            .await
            .unwrap()
            .contains(&policy.id);
        assert_eq!(live, timing == FaultTiming::Before);
        assert_eq!(live, indexed);
    }
}

#[tokio::test]
async fn conflicting_creators_cannot_leave_an_unindexed_policy() {
    let store = MemoryStateStore::new();
    let first = policy("first");
    let second = policy("second");
    let (a, b) = tokio::join!(
        quotas::create(&store, &first),
        quotas::create(&store, &second)
    );
    assert_ne!(a.is_ok(), b.is_ok());
    let ids = quotas::read_index(&store, &quotas::index_key("ns", "tenant"))
        .await
        .unwrap();
    assert_eq!(ids.len(), 1);
    assert_eq!(
        quotas::load(&store, "first").await.unwrap().is_some(),
        a.is_ok()
    );
    assert_eq!(
        quotas::load(&store, "second").await.unwrap().is_some(),
        b.is_ok()
    );
}

#[tokio::test]
async fn deletion_keeps_a_versioned_empty_index_and_value_fences_recreation() {
    let store = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
    let original = policy("reused");
    quotas::create(store.as_ref(), &original).await.unwrap();
    let (raw, version) = store
        .get_versioned(&quotas::policy_key("reused"))
        .await
        .unwrap()
        .unwrap();
    let (reached, resume) = store
        .pause_next_read(
            KeyKind::Quota,
            ReadOperation::GetVersioned,
            FaultTiming::After,
        )
        .unwrap();
    let deleting = tokio::spawn({
        let store = store.clone();
        async move { quotas::delete_canonical(store.as_ref(), "reused", "ns", "tenant", None).await }
    });
    reached.await.unwrap();
    quotas::delete_canonical(store.as_ref(), "reused", "ns", "tenant", None)
        .await
        .unwrap();
    let empty = store
        .get_versioned(&quotas::index_key("ns", "tenant"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(empty, ("[]".into(), 2));
    let mut replacement = original.clone();
    replacement.tenant = "other".into();
    quotas::create(store.as_ref(), &replacement).await.unwrap();
    resume.send(()).unwrap();
    assert!(matches!(
        deleting.await.unwrap(),
        Err(quotas::QuotaMutationError::Conflict(_))
    ));
    let mut stale_patch = original;
    stale_patch.max_actions = 1;
    assert!(
        !quotas::replace_observed(store.as_ref(), &stale_patch, &raw, version)
            .await
            .unwrap()
    );
    let current = quotas::load(store.as_ref(), "reused")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.tenant, "other");
    assert_eq!(current.max_actions, 10);
    assert_eq!(
        quotas::read_index(store.as_ref(), &quotas::index_key("ns", "other"))
            .await
            .unwrap(),
        vec!["reused"]
    );
    assert_eq!(
        store
            .get_versioned(&quotas::index_key("ns", "tenant"))
            .await
            .unwrap()
            .unwrap(),
        empty
    );
}

#[tokio::test]
async fn lost_update_response_preserves_one_coherent_index_revision() {
    let inner = Arc::new(MemoryStateStore::new());
    let store = FaultStore::new(inner.clone());
    let mut policy = policy("policy");
    quotas::create(&store, &policy).await.unwrap();
    let (raw, version) = store
        .get_versioned(&quotas::policy_key(&policy.id))
        .await
        .unwrap()
        .unwrap();
    policy.max_actions = 20;
    store
        .fail_next(
            KeyKind::Quota,
            WriteOperation::ConditionalBatch,
            FaultTiming::After,
        )
        .unwrap();
    assert!(
        quotas::replace_observed(&store, &policy, &raw, version)
            .await
            .is_err()
    );
    assert_eq!(
        quotas::load(&store, &policy.id)
            .await
            .unwrap()
            .unwrap()
            .max_actions,
        20
    );
    assert_eq!(
        store
            .get_versioned(&quotas::index_key("ns", "tenant"))
            .await
            .unwrap()
            .unwrap()
            .1,
        2
    );
    assert!(
        !quotas::replace_observed(&store, &policy, &raw, version)
            .await
            .unwrap()
    );
}

fn budget() -> acteon_state::scan::ScanBudget {
    acteon_state::scan::ScanBudget {
        max_records: 2,
        max_pages: 1,
        page_size: 2,
        max_duration: std::time::Duration::from_secs(1),
    }
}

#[tokio::test]
async fn bounded_repair_survives_restart_and_lost_acknowledgements() {
    for timing in [FaultTiming::Before, FaultTiming::After] {
        let inner = Arc::new(MemoryStateStore::new());
        let store = FaultStore::new(inner.clone());
        // Older failed creates can leave two live canonical policies with the
        // same scope. Repair preserves both rather than disabling either.
        for id in ["first", "second"] {
            inner
                .set(
                    &quotas::policy_key(id),
                    &serde_json::to_string(&policy(id)).unwrap(),
                    None,
                )
                .await
                .unwrap();
        }
        store
            .fail_next(KeyKind::Quota, WriteOperation::ConditionalBatch, timing)
            .unwrap();
        let mut progress = quotas::QuotaRepairProgress::default();
        assert!(progress.tick(&store, budget()).await.is_err());
        // Restart loses the in-memory cursor; canonical rows remain durable
        // repair work and completed index commits are idempotent.
        let mut restarted = quotas::QuotaRepairProgress::default();
        for _ in 0..20 {
            let stats = restarted.tick(&store, budget()).await.unwrap();
            // Memory pages examine one lookahead key to produce a continuation.
            assert!(stats.records <= 2 && stats.pages <= 1 && stats.examined <= 3);
        }
        let loaded = quotas::load_scope(&store, "ns", "tenant").await.unwrap();
        assert_eq!(loaded.len(), 2);
        assert!(loaded.iter().all(|policy| policy.enabled));
    }
}

#[tokio::test]
async fn oversized_legacy_scope_stays_blocked_until_a_complete_fenced_audit() {
    let store = MemoryStateStore::new();
    for n in 0..=acteon_core::MAX_POLICIES_PER_BUCKET {
        let mut policy = policy(&format!("policy-{n:03}"));
        policy.provider = Some(format!("provider-{n}"));
        store
            .set(
                &quotas::policy_key(&policy.id),
                &serde_json::to_string(&policy).unwrap(),
                None,
            )
            .await
            .unwrap();
    }
    let mut progress = quotas::QuotaRepairProgress::default();
    let index = quotas::index_key("ns", "tenant");
    let mut blocked = false;
    for _ in 0..100 {
        progress.tick(&store, budget()).await.unwrap();
        if store
            .get(&index)
            .await
            .unwrap()
            .is_some_and(|raw| raw.starts_with('{'))
        {
            blocked = true;
            break;
        }
    }
    assert!(blocked);
    for _ in 0..60 {
        progress.tick(&store, budget()).await.unwrap();
        assert!(quotas::load_scope(&store, "ns", "tenant").await.is_err());
    }
    assert!(quotas::create(&store, &policy("new")).await.is_err());
    let excess = format!("policy-{:03}", acteon_core::MAX_POLICIES_PER_BUCKET);
    quotas::delete_canonical(&store, &excess, "ns", "tenant", None)
        .await
        .unwrap();
    assert!(
        quotas::load_scope(&store, "ns", "tenant").await.is_err(),
        "delete must not prematurely clear the blocked marker"
    );
    let mut repaired = false;
    for _ in 0..200 {
        let stats = progress.tick(&store, budget()).await.unwrap();
        assert!(stats.records <= 2 && stats.pages <= 1);
        if let Ok(policies) = quotas::load_scope(&store, "ns", "tenant").await {
            assert_eq!(policies.len(), acteon_core::MAX_POLICIES_PER_BUCKET);
            assert!(policies.iter().all(|policy| policy.enabled));
            repaired = true;
            break;
        }
    }
    assert!(repaired);
}

#[tokio::test]
async fn failed_audit_read_cannot_publish_an_incomplete_policy_set() {
    let store = FaultStore::new(Arc::new(MemoryStateStore::new()));
    for id in ["policy-a", "policy-b"] {
        store
            .set(
                &quotas::policy_key(id),
                &serde_json::to_string(&policy(id)).unwrap(),
                None,
            )
            .await
            .unwrap();
    }
    store.set(&quotas::index_key("ns", "tenant"), &serde_json::json!({
        "format": "acteon.quota-index.blocked.v1", "namespace": "ns", "tenant": "tenant", "ids": []
    }).to_string(), None).await.unwrap();
    let mut progress = quotas::QuotaRepairProgress::default();
    progress.tick(&store, budget()).await.unwrap(); // Discover blocked marker.
    store
        .fail_next_read(
            KeyKind::Quota,
            ReadOperation::GetVersioned,
            FaultTiming::Before,
        )
        .unwrap();
    assert!(progress.tick(&store, budget()).await.is_err());
    assert!(quotas::load_scope(&store, "ns", "tenant").await.is_err());
    let mut repaired = false;
    for _ in 0..30 {
        progress.tick(&store, budget()).await.unwrap();
        if let Ok(policies) = quotas::load_scope(&store, "ns", "tenant").await {
            assert_eq!(
                policies.len(),
                2,
                "failed row must be rediscovered before unblocking"
            );
            repaired = true;
        }
    }
    assert!(repaired);
}

#[tokio::test]
async fn scoped_reader_retries_a_changed_revision_and_rejects_foreign_records() {
    let store = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
    let mut policy = policy("policy");
    quotas::create(store.as_ref(), &policy).await.unwrap();
    let (raw, version) = store
        .get_versioned(&quotas::policy_key(&policy.id))
        .await
        .unwrap()
        .unwrap();
    let (reached, resume) = store
        .pause_next_read(KeyKind::Quota, ReadOperation::Get, FaultTiming::After)
        .unwrap();
    let reader = tokio::spawn({
        let store = store.clone();
        async move {
            quotas::load_scope(store.as_ref(), "ns", "tenant")
                .await
                .unwrap()
        }
    });
    reached.await.unwrap();
    policy.max_actions = 20;
    assert!(
        quotas::replace_observed(store.as_ref(), &policy, &raw, version)
            .await
            .unwrap()
    );
    resume.send(()).unwrap();
    assert_eq!(reader.await.unwrap()[0].max_actions, 20);
    store
        .set(&quotas::index_key("ns", "other"), "[\"policy\"]", None)
        .await
        .unwrap();
    assert!(matches!(
        quotas::load_scope(store.as_ref(), "ns", "other").await,
        Err(quotas::QuotaMutationError::Invalid(_))
    ));
}
