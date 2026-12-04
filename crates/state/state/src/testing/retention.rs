use acteon_core::RetentionPolicy;
use chrono::Utc;

use super::catalog_discovery::assert_hint;
use crate::{StateError, StateStore, retention};

pub(super) async fn run(store: &dyn StateStore) -> Result<(), StateError> {
    verify(store)
        .await
        .map_err(|error| StateError::Backend(error.to_string()))?;
    verify_pages(store).await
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

/// Discovery remains bounded and continues after the row named by a cursor is
/// deleted. Duplicate legacy scopes must remain administratively discoverable.
async fn verify_pages(store: &dyn StateStore) -> Result<(), StateError> {
    use crate::{BatchChange, BatchCondition, ConditionalMutation, KeyKind, catalog_index};
    let scope = acteon_core::TenantContext::new("retention-page", "duplicates");
    let mut keys = Vec::new();
    for n in 0..7 {
        let key = retention::policy_key(&format!("retention-page-{n}"));
        let value = serde_json::json!({"id":key.id, "namespace":scope.namespace,
            "tenant":if n == 6 { "foreign" } else { &scope.tenant }})
        .to_string();
        assert!(
            catalog_index::commit(
                store,
                &[ConditionalMutation {
                    key: &key,
                    condition: BatchCondition::Absent,
                    change: BatchChange::Put(&value),
                }]
            )
            .await?
        );
        keys.push(key);
    }
    let mut cursor = None;
    let mut found = std::collections::BTreeSet::new();
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        loop {
            let page = catalog_index::page(store, &scope, KeyKind::Retention, cursor.as_deref(), 2)
                .await?;
            assert!(page.entries.len() <= 2);
            if !page.index_migration {
                assert!(page.examined <= 3);
            }
            for (canonical, _) in page.entries {
                assert!(found.insert(canonical.clone()), "no duplicate rows");
                let key = keys
                    .iter()
                    .find(|key| key.canonical() == canonical)
                    .unwrap();
                assert_ne!(key, keys.last().unwrap(), "foreign scope never returned");
                let (raw, version) = store.get_versioned(key).await?.unwrap();
                assert!(
                    catalog_index::commit(
                        store,
                        &[ConditionalMutation {
                            key,
                            condition: BatchCondition::Matches {
                                value: &raw,
                                version
                            },
                            change: BatchChange::Delete,
                        }]
                    )
                    .await?
                );
            }
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        Ok::<_, StateError>(())
    })
    .await
    .expect("retention paging eventually completes")?;
    assert_eq!(found.len(), 6);
    let foreign = keys.last().unwrap();
    let (raw, version) = store.get_versioned(foreign).await?.unwrap();
    assert!(
        catalog_index::commit(
            store,
            &[ConditionalMutation {
                key: foreign,
                condition: BatchCondition::Matches {
                    value: &raw,
                    version
                },
                change: BatchChange::Delete,
            }]
        )
        .await?
    );
    Ok(())
}
