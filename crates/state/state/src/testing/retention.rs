use acteon_core::RetentionPolicy;
use chrono::Utc;

use super::catalog_discovery::assert_hint;
use crate::{StateError, StateStore, retention};

pub(super) async fn run(store: &dyn StateStore) -> Result<(), StateError> {
    verify(store)
        .await
        .map_err(|error| StateError::Backend(error.to_string()))
}

async fn verify(store: &dyn StateStore) -> Result<(), retention::RetentionError> {
    let now = Utc::now();
    let mut policy = RetentionPolicy {
        id: "retention-catalog".into(),
        namespace: "retention_%*?".into(),
        tenant: "tenant_%*?".into(),
        enabled: true,
        audit_ttl_seconds: Some(60),
        state_ttl_seconds: None,
        event_ttl_seconds: None,
        timeline_ttl_seconds: None,
        cdc_ledger_ttl_seconds: None,
        cdc_archive_ttl_seconds: None,
        compliance_hold: false,
        created_at: now,
        updated_at: now,
        description: None,
        labels: std::collections::HashMap::default(),
    };
    retention::create(store, &policy).await?;
    let key = retention::policy_key(&policy.id);
    assert_hint(store, &key, &policy.namespace, &policy.tenant, true).await?;
    let mut duplicate = policy.clone();
    duplicate.id = "retention-duplicate".into();
    assert!(matches!(
        retention::create(store, &duplicate).await,
        Err(retention::RetentionError::Conflict(_))
    ));
    assert!(retention::load(store, &duplicate.id).await?.is_none());
    let old = retention::load(store, &policy.id).await?.unwrap();
    policy.compliance_hold = true;
    assert!(retention::replace_observed(store, &old, &policy).await?);
    assert!(!retention::delete_observed(store, &old).await?);
    let current = retention::load(store, &policy.id).await?.unwrap();
    assert!(current.value().compliance_hold);
    assert_cold_scope(store, &policy).await;
    let scope = acteon_core::TenantContext::new(&policy.namespace, &policy.tenant);
    let mut cursor = None;
    let mut found = Vec::new();
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        loop {
            let page = crate::catalog_index::page(
                store,
                &scope,
                crate::KeyKind::Retention,
                cursor.as_deref(),
                2,
            )
            .await?;
            found.extend(page.entries);
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        Ok::<_, StateError>(())
    })
    .await
    .expect("retention discovery completes")?;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].0, key.canonical());
    assert!(
        retention::load_scope(store, &policy.namespace, &policy.tenant)
            .await?
            .unwrap()
            .compliance_hold
    );
    assert!(retention::delete_observed(store, &current).await?);
    assert_hint(store, &key, &policy.namespace, &policy.tenant, false).await?;
    assert!(
        store
            .get(&retention::index_key(&policy.namespace, &policy.tenant))
            .await?
            .is_none()
    );
    assert!(
        retention::load_scope(store, &policy.namespace, &policy.tenant)
            .await?
            .is_none()
    );
    assert!(
        store
            .get(&retention::revision_key(&policy.namespace, &policy.tenant))
            .await?
            .is_some(),
        "scope revision survives deletion"
    );
    Ok(())
}

async fn assert_cold_scope(store: &dyn StateStore, policy: &RetentionPolicy) {
    // Exercise a genuinely cold internal consumer, with no caller-managed
    // cursor and no earlier scan warming native backend indexes.
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        loop {
            match retention::load_scope(store, &policy.namespace, &policy.tenant).await {
                Ok(Some(value)) => {
                    assert!(value.compliance_hold);
                    break;
                }
                Err(retention::RetentionError::Conflict(message))
                    if message.contains("migration") => {}
                other => panic!(
                    "cold retention lookup failed: {}",
                    match other {
                        Ok(_) => "missing policy".into(),
                        Err(error) => error.to_string(),
                    }
                ),
            }
        }
    })
    .await
    .expect("internal retention migration makes durable progress");
}
