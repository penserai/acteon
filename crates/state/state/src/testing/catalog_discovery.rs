use std::collections::BTreeMap;
use std::time::Duration;

use acteon_core::TenantContext;

use crate::{KeyKind, StateError, StateKey, StateStore, catalog_index};

/// Check writer output directly so a later migration cannot mask a missing hint.
pub(super) async fn assert_hint(
    store: &dyn StateStore,
    key: &StateKey,
    namespace: &str,
    tenant: &str,
    present: bool,
) -> Result<(), StateError> {
    let hint = StateKey::new(
        namespace,
        tenant,
        KeyKind::Custom(format!("catalog_discovery_v1_{}", key.kind)),
        &key.id,
    );
    let raw = store.get(&hint).await?;
    assert_eq!(raw.is_some(), present, "discovery for {}", key.canonical());
    if let Some(raw) = raw {
        assert_eq!(serde_json::from_str::<StateKey>(&raw).unwrap(), *key);
    }
    Ok(())
}

/// Shared backend contract: discover orphan legacy rows, including oversized
/// quota scopes, with bounded requests and exact scope matching.
pub(super) async fn run(store: &dyn StateStore) -> Result<(), StateError> {
    let scope = TenantContext::new("discovery_%*?[x]\\", "tenant_%*?\"\\");
    let foreign = TenantContext::new("discovery_XX", "tenant_XX");
    let mut expected = BTreeMap::new();
    let mut keys = Vec::new();
    for number in 0..37 {
        let key = StateKey::new(
            "_system",
            "_quotas",
            KeyKind::Quota,
            format!("discovery-{number:03}"),
        );
        let owner = if number == 36 { &foreign } else { &scope };
        let raw =
            serde_json::json!({"id":key.id,"namespace":owner.namespace,"tenant":owner.tenant})
                .to_string();
        store.set(&key, &raw, None).await?;
        if number != 36 {
            expected.insert(key.canonical(), raw);
        }
        keys.push((key, owner));
    }
    let scalar = StateKey::new("_system", "_quotas", KeyKind::Quota, "idx:discovery");
    store.set(&scalar, "[\"missing\"]", None).await?;
    let mut found = BTreeMap::new();
    let mut cursor = None;
    // Redis may have a sparse legacy index. Each request remains bounded while
    // this test follows empty continuation pages under an overall deadline.
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let page =
                catalog_index::page(store, &scope, KeyKind::Quota, cursor.as_deref(), 7).await?;
            assert!(page.entries.len() <= 7);
            if !page.index_migration {
                assert!(page.examined <= 8);
            }
            for (key, value) in page.entries {
                assert!(found.insert(key, value).is_none());
            }
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        Ok::<_, StateError>(())
    })
    .await
    .expect("bounded migration must finish")?;
    assert_eq!(found, expected);
    for (key, owner) in keys {
        assert_hint(
            store,
            &key,
            owner.namespace.as_str(),
            owner.tenant.as_str(),
            true,
        )
        .await?;
        // Leave the shared backend clean for other conformance contracts.
        let (raw, version) = store.get_versioned(&key).await?.unwrap();
        assert!(
            catalog_index::commit(
                store,
                &[crate::ConditionalMutation {
                    key: &key,
                    condition: crate::BatchCondition::Matches {
                        version,
                        value: &raw
                    },
                    change: crate::BatchChange::Delete,
                }]
            )
            .await?
        );
        assert_hint(
            store,
            &key,
            owner.namespace.as_str(),
            owner.tenant.as_str(),
            false,
        )
        .await?;
    }
    store.delete(&scalar).await?;
    Ok(())
}
