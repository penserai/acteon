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
async fn authoritative_policies_survive_expiry_and_distributed_invalidation() {
    let store = MemoryStateStore::new();
    let now = Utc::now();
    let initial = policy("local");
    let cache = QuotaCache::new(HashMap::from([("ns:tenant".into(), vec![initial])]));
    let mut durable = policy("provider");
    durable.provider = Some("email".into());
    quotas::create(&store, &durable).await.unwrap();
    for seconds in [0, 61, 3600] {
        cache.invalidate_all();
        cache.invalidate("ns", "tenant");
        let found = cache
            .load(
                &store,
                "ns",
                "tenant",
                now + chrono::Duration::seconds(seconds),
            )
            .await
            .unwrap();
        assert_eq!(found.len(), 2);
        assert!(found.iter().any(|policy| policy.id == "local"));
        assert!(found.iter().any(|policy| policy.id == "provider"));
    }
    let mut updated = policy("local");
    updated.max_actions = 1;
    cache.set(updated);
    assert_eq!(
        cache
            .load(&store, "ns", "tenant", now + chrono::Duration::days(1))
            .await
            .unwrap()
            .iter()
            .find(|policy| policy.id == "local")
            .unwrap()
            .max_actions,
        1
    );
    cache.remove("ns", "tenant", "local").unwrap();
    assert_eq!(
        cache.load(&store, "ns", "tenant", now).await.unwrap()[0].id,
        "provider"
    );
}

#[tokio::test]
async fn missing_scope_cache_is_bounded_without_evicting_authoritative_definitions() {
    let store = MemoryStateStore::new();
    let now = Utc::now();
    let cache = QuotaCache::new(HashMap::new());
    cache.set(policy("local"));
    for n in 0..MAX_CACHED_BUCKETS + 20 {
        assert_eq!(
            cache
                .load(&store, "ns", &format!("miss-{n}"), now)
                .await
                .unwrap()
                .len(),
            0
        );
    }
    assert_eq!(cache.snapshot.read().buckets.len(), MAX_CACHED_BUCKETS);
    assert_eq!(
        cache.load(&store, "ns", "tenant", now).await.unwrap()[0].id,
        "local"
    );
    assert_eq!(cache.snapshot.read().buckets.len(), MAX_CACHED_BUCKETS);
}

#[tokio::test]
async fn local_overrides_cannot_hide_durable_corruption_or_collide_with_other_scopes() {
    let store = MemoryStateStore::new();
    quotas::create(&store, &policy("durable")).await.unwrap();
    let cache = QuotaCache::new(HashMap::new());
    cache.set(policy("different-id-same-scope"));
    assert!(matches!(
        cache.load(&store, "ns", "tenant", Utc::now()).await,
        Err(quotas::QuotaMutationError::Invalid(_))
    ));
    cache.remove("ns", "tenant", "different-id-same-scope");
    let mut local = policy("durable");
    local.max_actions = 1;
    cache.set(local);
    assert_eq!(
        cache
            .load(&store, "ns", "tenant", Utc::now())
            .await
            .unwrap()[0]
            .max_actions,
        1
    );
    store
        .set(&quotas::index_key("ns", "tenant"), "{malformed-json", None)
        .await
        .unwrap();
    cache.invalidate_all();
    assert!(matches!(
        cache.load(&store, "ns", "tenant", Utc::now()).await,
        Err(quotas::QuotaMutationError::Invalid(_))
    ));
}

#[test]
fn combined_configuration_enforces_identity_and_the_shared_bucket_limit() {
    let durable = policy("shared-id");
    let mut wrong_scope = durable.clone();
    wrong_scope.provider = Some("other".into());
    assert!(merge_policies(&[durable], Some(&[wrong_scope])).is_err());
    let mut local = (0..acteon_core::MAX_POLICIES_PER_BUCKET)
        .map(|n| {
            let mut entry = policy(&format!("local-{n}"));
            entry.provider = Some(format!("provider-{n}"));
            entry
        })
        .collect::<Vec<_>>();
    assert_eq!(
        merge_policies(&[], Some(&local)).unwrap().len(),
        acteon_core::MAX_POLICIES_PER_BUCKET
    );
    assert!(merge_policies(&[policy("durable")], Some(&local)).is_err());
    local.pop();
    assert_eq!(
        merge_policies(&[policy("durable")], Some(&local))
            .unwrap()
            .len(),
        acteon_core::MAX_POLICIES_PER_BUCKET
    );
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
        cache.set(changed);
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
    cache.set(policy("accepted"));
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
