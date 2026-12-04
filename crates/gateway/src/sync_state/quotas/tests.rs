use super::*;
use std::sync::Arc;

use acteon_core::{OverageBehavior, QuotaWindow};
use acteon_state::testing::faults::{FaultStore, FaultTiming, ReadOperation};
use acteon_state::{KeyKind, quotas};
use acteon_state_memory::MemoryStateStore;

fn policy(id: &str) -> QuotaPolicy {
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
        created_at: Utc::now(),
        updated_at: Utc::now(),
        description: None,
        labels: HashMap::new(),
    }
}

#[tokio::test]
async fn local_edit_cannot_be_replaced_by_an_inflight_empty_or_stale_read() {
    for existed in [false, true] {
        let inner = Arc::new(MemoryStateStore::new());
        if existed {
            quotas::create(inner.as_ref(), &policy("policy"))
                .await
                .unwrap();
        }
        let store = Arc::new(FaultStore::new(inner));
        let cache = Arc::new(QuotaCache::new(HashMap::new()));
        let (reached, resume) = store
            .pause_read_after_matches(
                KeyKind::Quota,
                ReadOperation::GetVersioned,
                FaultTiming::After,
                1,
            )
            .unwrap();
        let pending = tokio::spawn({
            let cache = cache.clone();
            let store = store.clone();
            async move {
                cache
                    .load(store.as_ref(), "ns", "tenant", Utc::now())
                    .await
                    .unwrap()
            }
        });
        reached.await.unwrap();
        let mut changed = policy("policy");
        changed.max_actions = 1;
        cache.set(changed, Utc::now());
        resume.send(()).unwrap();
        assert_eq!(pending.await.unwrap()[0].max_actions, 1);
        assert_eq!(cache.all()[0].max_actions, 1);
    }
}

#[tokio::test]
async fn accepted_update_or_delete_invalidates_a_read_after_its_final_revision_check() {
    for delete in [false, true] {
        let inner = Arc::new(MemoryStateStore::new());
        let policy = policy("policy");
        quotas::create(inner.as_ref(), &policy).await.unwrap();
        let store = Arc::new(FaultStore::new(inner.clone()));
        let cache = Arc::new(QuotaCache::new(HashMap::new()));
        let (reached, resume) = store
            .pause_read_after_matches(
                KeyKind::Quota,
                ReadOperation::GetVersioned,
                FaultTiming::After,
                1,
            )
            .unwrap();
        let pending = tokio::spawn({
            let cache = cache.clone();
            let store = store.clone();
            async move {
                cache
                    .load(store.as_ref(), "ns", "tenant", Utc::now())
                    .await
                    .unwrap()
            }
        });
        reached.await.unwrap();
        if delete {
            quotas::delete_canonical(inner.as_ref(), "policy", "ns", "tenant", None)
                .await
                .unwrap();
        } else {
            let mut changed = policy;
            changed.max_actions = 1;
            quotas::upsert(inner.as_ref(), &changed).await.unwrap();
        }
        cache.invalidate("ns", "tenant");
        resume.send(()).unwrap();
        let found = pending.await.unwrap();
        if delete {
            assert!(found.is_empty());
            assert!(cache.all().is_empty());
        } else {
            assert_eq!(found[0].max_actions, 1);
            assert_eq!(cache.all()[0].max_actions, 1);
        }
    }
}

#[tokio::test]
async fn durable_create_on_a_cold_replica_retains_existing_scope_policies() {
    let store = MemoryStateStore::new();
    quotas::create(&store, &policy("generic")).await.unwrap();
    let cache = QuotaCache::new(HashMap::new());
    let mut added = policy("provider");
    added.provider = Some("email".into());
    quotas::create(&store, &added).await.unwrap();
    cache.invalidate("ns", "tenant");
    let found = cache
        .load(&store, "ns", "tenant", Utc::now())
        .await
        .unwrap();
    assert_eq!(found.len(), 2);
    assert!(found.iter().any(|policy| policy.id == "generic"));
    assert!(found.iter().any(|policy| policy.id == "provider"));
}

#[tokio::test]
async fn an_obsolete_failed_read_cannot_bypass_an_accepted_local_policy() {
    let store = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
    let cache = Arc::new(QuotaCache::new(HashMap::new()));
    let (reached, resume) = store
        .pause_next_read(
            KeyKind::Quota,
            ReadOperation::GetVersioned,
            FaultTiming::Before,
        )
        .unwrap();
    let pending = tokio::spawn({
        let cache = cache.clone();
        let store = store.clone();
        async move {
            cache
                .load(store.as_ref(), "ns", "tenant", Utc::now())
                .await
                .unwrap()
        }
    });
    reached.await.unwrap();
    // The second revision read fails after the local mutation has been accepted.
    store
        .fail_next_read(
            KeyKind::Quota,
            ReadOperation::GetVersioned,
            FaultTiming::Before,
        )
        .unwrap();
    cache.set(policy("accepted"), Utc::now());
    resume.send(()).unwrap();
    assert_eq!(pending.await.unwrap()[0].id, "accepted");
}

#[tokio::test]
async fn ttl_refresh_and_overlapping_reads_preserve_complete_buckets() {
    let inner = Arc::new(MemoryStateStore::new());
    let initial = policy("policy");
    quotas::create(inner.as_ref(), &initial).await.unwrap();
    let store = Arc::new(FaultStore::new(inner.clone()));
    let cache = Arc::new(QuotaCache::new(HashMap::new()));
    let now = Utc::now();
    assert_eq!(
        cache
            .load(store.as_ref(), "ns", "tenant", now)
            .await
            .unwrap()[0]
            .max_actions,
        10
    );
    let mut changed = initial;
    changed.max_actions = 2;
    quotas::upsert(inner.as_ref(), &changed).await.unwrap();
    assert_eq!(
        cache
            .load(store.as_ref(), "ns", "tenant", now)
            .await
            .unwrap()[0]
            .max_actions,
        10
    );
    let later = now + chrono::Duration::seconds(CACHE_TTL_SECS);
    let (reached, resume) = store
        .pause_next_read(
            KeyKind::Quota,
            ReadOperation::GetVersioned,
            FaultTiming::After,
        )
        .unwrap();
    let pending = tokio::spawn({
        let cache = cache.clone();
        let store = store.clone();
        async move {
            cache
                .load(store.as_ref(), "ns", "tenant", later)
                .await
                .unwrap()
        }
    });
    reached.await.unwrap();
    assert_eq!(
        cache
            .load(store.as_ref(), "ns", "tenant", later)
            .await
            .unwrap()[0]
            .max_actions,
        2
    );
    resume.send(()).unwrap();
    assert_eq!(pending.await.unwrap()[0].max_actions, 2);
}

#[tokio::test]
async fn full_publication_invalidation_fences_inflight_reads_and_all_warm_buckets() {
    let inner = Arc::new(MemoryStateStore::new());
    let first = policy("first");
    let mut second = policy("second");
    second.tenant = "other".into();
    quotas::create(inner.as_ref(), &first).await.unwrap();
    quotas::create(inner.as_ref(), &second).await.unwrap();
    let store = Arc::new(FaultStore::new(inner.clone()));
    let cache = Arc::new(QuotaCache::new(HashMap::new()));
    cache
        .load(store.as_ref(), "ns", "tenant", Utc::now())
        .await
        .unwrap();
    let (reached, resume) = store
        .pause_read_after_matches(
            KeyKind::Quota,
            ReadOperation::GetVersioned,
            FaultTiming::After,
            1,
        )
        .unwrap();
    let pending = tokio::spawn({
        let store = store.clone();
        let cache = cache.clone();
        async move {
            cache
                .load(store.as_ref(), "ns", "other", Utc::now())
                .await
                .unwrap()
        }
    });
    reached.await.unwrap();
    let mut updated = first;
    updated.max_actions = 1;
    second.max_actions = 2;
    quotas::upsert(inner.as_ref(), &updated).await.unwrap();
    quotas::upsert(inner.as_ref(), &second).await.unwrap();
    cache.invalidate_all();
    assert!(cache.all().is_empty());
    resume.send(()).unwrap();
    assert_eq!(pending.await.unwrap()[0].max_actions, 2);
    assert_eq!(
        cache
            .load(store.as_ref(), "ns", "tenant", Utc::now())
            .await
            .unwrap()[0]
            .max_actions,
        1
    );
}
