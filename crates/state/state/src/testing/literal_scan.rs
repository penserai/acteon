use std::collections::BTreeMap;

use crate::{KeyKind, StateError, StateKey, StateStore};

/// Scope, kind and ID prefixes are literal in every legacy and paged scan API.
/// The same cases exercise SQL LIKE and Redis glob metacharacters.
pub async fn run(store: &dyn StateStore) -> Result<(), StateError> {
    for (case, (literal, decoy)) in [
        ("value_", "valueX"),
        ("value%", "valueXYZ"),
        ("value?", "valueX"),
        ("value[ab]", "valuea"),
        ("value*", "valueXYZ"),
        ("value\\x", "valuex"),
        ("value!_", "value!X"),
    ]
    .into_iter()
    .enumerate()
    {
        for dimension in 0..4 {
            let base = format!("literal-{case}-{dimension}");
            let mut own = [base.clone(), "tenant".into(), base, "id".into()];
            let mut other = own.clone();
            own[dimension].push_str(literal);
            other[dimension].push_str(decoy);
            let own_key = key(&own);
            let other_key = key(&other);
            store.set(&own_key, "own", None).await?;
            store.set(&other_key, "other", None).await?;
            assert_scans(store, &own_key, false).await?;
            if dimension == 2 {
                // Wildcards must not swallow key segments and mistake a kind
                // marker inside an ID for the actual kind.
                let misleading = StateKey::new(
                    own[0].as_str(),
                    own[1].as_str(),
                    KeyKind::Custom("decoy-kind".into()),
                    format!("id:{}:tail", own[2]),
                );
                store.set(&misleading, "other", None).await?;
                assert_scans(store, &own_key, true).await?;
                store.delete(&misleading).await?;
            }
            store.delete(&own_key).await?;
            store.delete(&other_key).await?;
        }
    }
    Ok(())
}

fn key(parts: &[String; 4]) -> StateKey {
    StateKey::new(
        parts[0].as_str(),
        parts[1].as_str(),
        KeyKind::Custom(parts[2].clone()),
        &parts[3],
    )
}

async fn assert_scans(
    store: &dyn StateStore,
    key: &StateKey,
    global: bool,
) -> Result<(), StateError> {
    let expected = BTreeMap::from([(key.canonical(), "own".to_owned())]);
    for mode in 0..3 {
        let mut rows = BTreeMap::new();
        let mut cursor = None;
        // Bounded scans can yield empty pages while discovering an index.
        // Cap traversal so a broken cursor fails rather than hanging CI.
        for _ in 0..10_000 {
            let kind = key.kind.clone();
            let (entries, next) = match (global, mode) {
                (false, 0) => (
                    store
                        .scan_keys(
                            key.namespace.as_str(),
                            key.tenant.as_str(),
                            kind,
                            Some(&key.id),
                        )
                        .await?,
                    None,
                ),
                (true, 0) => (store.scan_keys_by_kind(kind).await?, None),
                (false, 1) => {
                    let page = store
                        .scan_keys_page(
                            key.namespace.as_str(),
                            key.tenant.as_str(),
                            kind,
                            Some(&key.id),
                            cursor.as_deref(),
                            2,
                        )
                        .await?;
                    (page.entries, page.next_cursor)
                }
                (true, 1) => {
                    let page = store
                        .scan_keys_by_kind_page(kind, cursor.as_deref(), 2)
                        .await?;
                    (page.entries, page.next_cursor)
                }
                (false, _) => {
                    let page = store
                        .scan_keys_page_bounded(
                            key.namespace.as_str(),
                            key.tenant.as_str(),
                            kind,
                            Some(&key.id),
                            cursor.as_deref(),
                            2,
                        )
                        .await?;
                    (page.entries, page.next_cursor)
                }
                (true, _) => {
                    let page = store
                        .scan_keys_by_kind_page_bounded(kind, cursor.as_deref(), 2)
                        .await?;
                    (page.entries, page.next_cursor)
                }
            };
            rows.extend(entries);
            cursor = next;
            if cursor.is_none() {
                break;
            }
        }
        assert!(
            cursor.is_none(),
            "scan failed to terminate: {key:?}, global={global}, mode={mode}"
        );
        assert_eq!(
            rows, expected,
            "literal scan: {key:?}, global={global}, mode={mode}"
        );
    }
    Ok(())
}
