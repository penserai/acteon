use acteon_core::{OverageBehavior, QuotaPolicy, QuotaWindow};
use chrono::Utc;

use super::catalog_discovery::assert_hint;
use crate::{StateError, StateStore, quotas};

fn policy(id: &str, provider: Option<&str>) -> QuotaPolicy {
    QuotaPolicy {
        id: id.into(),
        namespace: "publication-test".into(),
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
        labels: [("_source".into(), "toml".into())].into(),
    }
}

pub(super) async fn run(store: &dyn StateStore) -> Result<(), StateError> {
    verify(store)
        .await
        .map_err(|error| StateError::Backend(error.to_string()))
}

async fn verify(store: &dyn StateStore) -> Result<(), quotas::QuotaMutationError> {
    let mut api = policy("publication-api", Some("email"));
    api.labels.clear();
    quotas::create(store, &api).await?;
    assert_hint(
        store,
        &quotas::policy_key(&api.id),
        &api.namespace,
        &api.tenant,
        true,
    )
    .await?;
    let original = policy("publication-old", None);
    quotas::publish_static_manifest(store, &[original]).await?;
    let mut replacement = policy("publication-new", None);
    replacement.max_actions = 2;
    let report = quotas::publish_static_manifest(store, std::slice::from_ref(&replacement)).await?;
    assert_eq!(report.deleted, 1);
    assert_hint(
        store,
        &quotas::policy_key("publication-old"),
        "publication-test",
        "tenant",
        false,
    )
    .await?;
    assert_hint(
        store,
        &quotas::policy_key("publication-new"),
        "publication-test",
        "tenant",
        true,
    )
    .await?;
    assert!(quotas::load(store, "publication-old").await?.is_none());
    let loaded = quotas::load_scope(store, "publication-test", "tenant").await?;
    assert_eq!(loaded.len(), 2);
    assert!(
        loaded
            .iter()
            .any(|policy| policy.id == "publication-new" && policy.max_actions == 2)
    );
    assert!(loaded.iter().any(|policy| policy.id == "publication-api"));

    // A later conflicting entry cannot partially update an earlier entry.
    replacement.max_actions = 99;
    assert!(
        quotas::publish_static_manifest(
            store,
            &[replacement, policy("publication-conflict", Some("email"))]
        )
        .await
        .is_err()
    );
    assert_eq!(
        quotas::load(store, "publication-new")
            .await?
            .unwrap()
            .max_actions,
        2
    );
    quotas::publish_static_manifest(store, &[]).await?;
    let loaded = quotas::load_scope(store, "publication-test", "tenant").await?;
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].id, "publication-api");
    quotas::delete_canonical(store, "publication-api", "publication-test", "tenant", None).await?;
    assert_hint(
        store,
        &quotas::policy_key("publication-api"),
        "publication-test",
        "tenant",
        false,
    )
    .await?;
    Ok(())
}
