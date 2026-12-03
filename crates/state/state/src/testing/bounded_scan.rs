use std::collections::{BTreeMap, BTreeSet};

use crate::{KeyKind, StateError, StateKey, StateStore};

/// Exercise native bounded paging against a fresh, isolated backend. Callers
/// separately cover expiry using their clock/TTL controls. Global page order is
/// backend-specific; completeness and scope isolation are universal.
pub async fn run_bounded_scan_conformance_tests(store: &dyn StateStore) -> Result<(), StateError> {
    super::repair_queue::run(store).await?;
    let kind = KeyKind::Custom("bounded-conformance".into());
    let mut expected = BTreeMap::new();
    for number in 0..32 {
        let tenant = if number % 2 == 0 { "one" } else { "two" };
        let key = StateKey::new(
            "bounded-ns",
            tenant,
            kind.clone(),
            format!("prefix_%/{number:03}"),
        );
        let value = number.to_string();
        store.set(&key, &value, None).await?;
        expected.insert(key.canonical(), value);
    }
    // A prefix is literal, including SQL wildcard characters, and scope is exact.
    store
        .set(
            &StateKey::new("bounded-ns", "one", kind.clone(), "prefixXX/hidden"),
            "hidden",
            None,
        )
        .await?;
    expected.insert(
        StateKey::new("bounded-ns", "one", kind.clone(), "prefixXX/hidden").canonical(),
        "hidden".into(),
    );
    for scoped in [true, false] {
        let mut cursor = None;
        let mut seen_cursors = BTreeSet::new();
        let mut observed = BTreeMap::new();
        for _ in 0..10_000 {
            let page = if scoped {
                store
                    .scan_keys_page_bounded(
                        "bounded-ns",
                        "one",
                        kind.clone(),
                        Some("prefix_%/"),
                        cursor.as_deref(),
                        5,
                    )
                    .await?
            } else {
                store
                    .scan_keys_by_kind_page_bounded(kind.clone(), cursor.as_deref(), 5)
                    .await?
            };
            if page.index_migration {
                assert_eq!(page.entries, [] as [(String, String); 0]);
                assert!(
                    page.backend_requests <= 3,
                    "one migration step cannot traverse the whole index"
                );
            } else {
                assert!(
                    page.examined <= 6,
                    "native candidate work must fit the budget plus lookahead"
                );
            }
            assert!(page.entries.len() <= 5);
            for (key, value) in page.entries {
                assert!(
                    observed.insert(key, value).is_none(),
                    "a stable traversal must not duplicate a row"
                );
            }
            cursor = page.next_cursor;
            let Some(next) = &cursor else {
                break;
            };
            assert!(
                seen_cursors.insert(next.clone()),
                "cursor must advance, including through empty pages"
            );
        }
        assert!(cursor.is_none(), "scan must terminate");
        let expected: BTreeMap<_, _> = expected
            .iter()
            .filter(|(key, _)| {
                !scoped || key.starts_with("bounded-ns:one:bounded-conformance:prefix_%/")
            })
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        assert_eq!(observed, expected);
    }
    test_invalid_scan_parameters(store, kind).await;
    Ok(())
}

async fn test_invalid_scan_parameters(store: &dyn StateStore, kind: KeyKind) {
    for limit in [0, 1_001] {
        assert!(
            store
                .scan_keys_page_bounded("bounded-ns", "one", kind.clone(), None, None, limit)
                .await
                .is_err()
        );
        assert!(
            store
                .scan_keys_by_kind_page_bounded(kind.clone(), None, limit)
                .await
                .is_err()
        );
    }
    assert!(
        store
            .scan_keys_page_bounded(
                "bounded-ns",
                "one",
                kind,
                None,
                Some("foreign:scope:state:key"),
                5
            )
            .await
            .is_err()
    );
}
