use std::collections::HashMap;
use std::sync::Arc;

use acteon_core::{OverageBehavior, QuotaPolicy, QuotaWindow};
use acteon_state::testing::faults::{FaultStore, FaultTiming, ReadOperation, WriteOperation};
use acteon_state::{KeyKind, StateStore, quotas};
use acteon_state_memory::MemoryStateStore;
use chrono::Utc;

fn policy(id: &str, provider: Option<&str>) -> QuotaPolicy {
    QuotaPolicy {
        id: id.into(),
        namespace: "ns".into(),
        tenant: "tenant".into(),
        provider: provider.map(str::to_owned),
        principal: None,
        per_principal: false,
        max_actions: 10,
        window: QuotaWindow::Daily,
        overage_behavior: OverageBehavior::Block,
        enabled: true,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        description: None,
        labels: HashMap::from([("_source".into(), "toml".into())]),
    }
}

async fn snapshot(store: &dyn StateStore) -> Vec<(String, String)> {
    let mut rows = store
        .scan_keys("_system", "_quotas", KeyKind::Quota, None)
        .await
        .unwrap();
    rows.sort();
    rows
}

#[tokio::test]
async fn interrupted_replacement_is_entirely_old_or_new_and_retry_is_idempotent() {
    for timing in [FaultTiming::Before, FaultTiming::After] {
        let inner = Arc::new(MemoryStateStore::new());
        let store = FaultStore::new(inner.clone());
        let old = vec![policy("generic", None), policy("removed", Some("email"))];
        quotas::publish_static_manifest(&store, &old).await.unwrap();
        let before = snapshot(inner.as_ref()).await;
        let mut changed = old[0].clone();
        changed.max_actions = 1;
        changed.created_at = Utc::now();
        let desired = vec![changed, policy("added", Some("slack"))];
        store
            .fail_next(KeyKind::Quota, WriteOperation::ConditionalBatch, timing)
            .unwrap();
        assert!(
            quotas::publish_static_manifest(&store, &desired)
                .await
                .is_err()
        );
        let after = snapshot(inner.as_ref()).await;
        if timing == FaultTiming::Before {
            assert_eq!(after, before);
        } else {
            assert_ne!(after, before);
            assert!(
                quotas::load(inner.as_ref(), "removed")
                    .await
                    .unwrap()
                    .is_none()
            );
            assert_eq!(
                quotas::load(inner.as_ref(), "generic")
                    .await
                    .unwrap()
                    .unwrap()
                    .max_actions,
                1
            );
            assert!(
                quotas::load(inner.as_ref(), "added")
                    .await
                    .unwrap()
                    .is_some()
            );
            assert_eq!(
                quotas::load_scope(inner.as_ref(), "ns", "tenant")
                    .await
                    .unwrap()
                    .len(),
                2
            );
        }
        quotas::publish_static_manifest(&store, &desired)
            .await
            .unwrap();
        let committed = snapshot(inner.as_ref()).await;
        quotas::publish_static_manifest(&store, &desired)
            .await
            .unwrap();
        assert_eq!(snapshot(inner.as_ref()).await, committed);
        assert_eq!(
            quotas::load(inner.as_ref(), "generic")
                .await
                .unwrap()
                .unwrap()
                .created_at,
            old[0].created_at
        );
    }
}

#[tokio::test]
async fn late_api_conflict_cannot_publish_earlier_entries_from_a_file() {
    let store = MemoryStateStore::new();
    let generic = policy("static", None);
    quotas::publish_static_manifest(&store, std::slice::from_ref(&generic))
        .await
        .unwrap();
    let mut api = policy("api-email", Some("email"));
    api.labels.clear();
    quotas::create(&store, &api).await.unwrap();
    let before = snapshot(&store).await;
    let mut changed = generic;
    changed.max_actions = 1;
    let error =
        quotas::publish_static_manifest(&store, &[changed, policy("static-email", Some("email"))])
            .await
            .unwrap_err();
    assert!(error.to_string().contains("scope conflicts"));
    assert_eq!(snapshot(&store).await, before);
}

#[tokio::test]
async fn concurrent_api_insertion_cannot_be_lost_by_a_stale_manifest_scan() {
    let inner = Arc::new(MemoryStateStore::new());
    let original = policy("static", None);
    quotas::publish_static_manifest(inner.as_ref(), std::slice::from_ref(&original))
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
    let pending = tokio::spawn({
        let store = store.clone();
        async move {
            let mut changed = original;
            changed.max_actions = 1;
            quotas::publish_static_manifest(store.as_ref(), &[changed])
                .await
                .unwrap()
        }
    });
    reached.await.unwrap();
    let mut api = policy("api-email", Some("email"));
    api.labels.clear();
    quotas::create(inner.as_ref(), &api).await.unwrap();
    resume.send(()).unwrap();
    pending.await.unwrap();
    let policies = quotas::load_scope(inner.as_ref(), "ns", "tenant")
        .await
        .unwrap();
    assert_eq!(policies.len(), 2);
    assert!(policies.iter().any(|p| p.id == "api-email"));
    assert!(
        policies
            .iter()
            .any(|p| p.id == "static" && p.max_actions == 1)
    );
}

#[tokio::test]
async fn an_older_atomic_writer_without_catalog_revision_cannot_lose_membership() {
    use acteon_state::{BatchChange, BatchCondition, ConditionalMutation};
    let inner = Arc::new(MemoryStateStore::new());
    let original = policy("static", None);
    quotas::publish_static_manifest(inner.as_ref(), std::slice::from_ref(&original))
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
    let pending = tokio::spawn({
        let store = store.clone();
        async move {
            let mut desired = original;
            desired.max_actions = 1;
            quotas::publish_static_manifest(store.as_ref(), &[desired])
                .await
                .unwrap()
        }
    });
    reached.await.unwrap();
    let mut added = policy("older-api", Some("email"));
    added.labels.clear();
    let index = quotas::index_key("ns", "tenant");
    let (raw, version) = inner.get_versioned(&index).await.unwrap().unwrap();
    assert!(
        inner
            .conditional_batch(&[
                ConditionalMutation {
                    key: &quotas::policy_key(&added.id),
                    condition: BatchCondition::Absent,
                    change: BatchChange::Put(&serde_json::to_string(&added).unwrap())
                },
                ConditionalMutation {
                    key: &index,
                    condition: BatchCondition::Matches {
                        version,
                        value: &raw
                    },
                    change: BatchChange::Put(r#"["static","older-api"]"#)
                },
            ])
            .await
            .unwrap()
    );
    resume.send(()).unwrap();
    pending.await.unwrap();
    let loaded = quotas::load_scope(inner.as_ref(), "ns", "tenant")
        .await
        .unwrap();
    assert_eq!(loaded.len(), 2);
    assert!(loaded.iter().any(|policy| policy.id == "older-api"));
    assert!(
        loaded
            .iter()
            .any(|policy| policy.id == "static" && policy.max_actions == 1)
    );
}

#[tokio::test]
async fn concurrent_reloads_replace_complete_sets_without_leaving_obsolete_records() {
    let inner = Arc::new(MemoryStateStore::new());
    quotas::publish_static_manifest(inner.as_ref(), &[policy("original", None)])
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
    let pending = tokio::spawn({
        let store = store.clone();
        async move {
            quotas::publish_static_manifest(store.as_ref(), &[policy("later", Some("slack"))])
                .await
                .unwrap()
        }
    });
    reached.await.unwrap();
    quotas::publish_static_manifest(inner.as_ref(), &[policy("intermediate", Some("email"))])
        .await
        .unwrap();
    resume.send(()).unwrap();
    pending.await.unwrap();
    let policies = quotas::load_scope(inner.as_ref(), "ns", "tenant")
        .await
        .unwrap();
    assert_eq!(policies.len(), 1);
    assert_eq!(policies[0].id, "later");
    assert!(
        quotas::load(inner.as_ref(), "original")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        quotas::load(inner.as_ref(), "intermediate")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn oversized_replacements_are_rejected_but_large_catalogs_allow_small_edits() {
    let store = MemoryStateStore::new();
    let mut policies: Vec<_> = (0..33)
        .map(|i| {
            let mut quota = policy(&format!("policy-{i}"), None);
            quota.tenant = format!("tenant-{i}");
            quota
        })
        .collect();
    let error = quotas::publish_static_manifest(&store, &policies)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("67 transaction keys"));
    assert_eq!(snapshot(&store).await, Vec::<(String, String)>::new());
    // Existing large catalogs remain usable; the bound concerns changed keys.
    for policy in &policies {
        quotas::create(&store, policy).await.unwrap();
    }
    quotas::publish_static_manifest(&store, &policies)
        .await
        .unwrap();
    policies[0].max_actions = 2;
    quotas::publish_static_manifest(&store, &policies)
        .await
        .unwrap();
    let before = snapshot(&store).await;
    assert_eq!(
        quotas::load(&store, "policy-0")
            .await
            .unwrap()
            .unwrap()
            .max_actions,
        2
    );
    assert!(quotas::publish_static_manifest(&store, &[]).await.is_err());
    assert_eq!(snapshot(&store).await, before);
}

#[tokio::test]
async fn corrupt_publication_revisions_preserve_the_current_configuration() {
    let store = MemoryStateStore::new();
    let original = policy("original", None);
    quotas::publish_static_manifest(&store, &[original])
        .await
        .unwrap();
    let before = snapshot(&store).await;
    let revision = acteon_state::StateKey::new(
        "_system",
        "_global",
        KeyKind::Custom("quota_catalog_revision".into()),
        "v",
    );
    for raw in ["broken", "-1", "9223372036854775807"] {
        store.set(&revision, raw, None).await.unwrap();
        assert!(
            quotas::publish_static_manifest(&store, &[policy("replacement", None)])
                .await
                .is_err()
        );
        let mut api = policy("api", Some("email"));
        api.labels.clear();
        assert!(quotas::create(&store, &api).await.is_err());
        assert_eq!(snapshot(&store).await, before);
    }
}

#[tokio::test]
async fn reload_restores_api_editable_fields_without_changing_static_identity() {
    let store = MemoryStateStore::new();
    let original = policy("static", None);
    quotas::publish_static_manifest(&store, std::slice::from_ref(&original))
        .await
        .unwrap();
    let (raw, version) = store
        .get_versioned(&quotas::policy_key("static"))
        .await
        .unwrap()
        .unwrap();
    let mut edited = original.clone();
    edited.per_principal = true;
    edited.max_actions = 2;
    assert!(
        quotas::replace_observed(&store, &edited, &raw, version)
            .await
            .unwrap()
    );
    quotas::publish_static_manifest(&store, &[original])
        .await
        .unwrap();
    let restored = quotas::load(&store, "static").await.unwrap().unwrap();
    assert!(!restored.per_principal);
    assert_eq!(restored.max_actions, 10);
}

#[tokio::test]
async fn publication_budget_includes_discovery_without_partial_writes() {
    let store = MemoryStateStore::new();
    let policies: Vec<_> = (0..22)
        .map(|number| {
            let mut record = policy(&format!("budget-{number}"), None);
            record.tenant = format!("tenant-{number}");
            record
        })
        .collect();
    let error = quotas::publish_static_manifest(&store, &policies)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("including scoped discovery"));
    assert!(snapshot(&store).await.is_empty());
    assert!(
        store
            .scan_keys_by_kind(KeyKind::Custom("catalog_discovery_v1_quota".into()))
            .await
            .unwrap()
            .is_empty()
    );
    quotas::publish_static_manifest(&store, &policies[..21])
        .await
        .unwrap();
    quotas::publish_static_manifest(&store, &policies)
        .await
        .unwrap();
}
