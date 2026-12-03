use std::collections::BTreeSet;

use crate::{DueIndex, KeyKind, StateError, StateKey, StateStore};

async fn index(
    store: &dyn StateStore,
    kind: DueIndex,
    key: &StateKey,
    deadline: i64,
) -> Result<(), StateError> {
    match kind {
        DueIndex::Timeout => store.index_timeout(key, deadline).await,
        DueIndex::ChainReady => store.index_chain_ready(key, deadline).await,
    }
}

async fn remove(store: &dyn StateStore, kind: DueIndex, key: &StateKey) -> Result<(), StateError> {
    match kind {
        DueIndex::Timeout => store.remove_timeout_index(key).await,
        DueIndex::ChainReady => store.remove_chain_ready_index(key).await,
    }
}

#[allow(clippy::too_many_lines)] // One shared mutation/cursor protocol across both indexes.
pub(super) async fn run(store: &dyn StateStore) -> Result<(), StateError> {
    for kind in [DueIndex::Timeout, DueIndex::ChainReady] {
        let key = |id: &str| StateKey::new("due-ns", "due-tenant", KeyKind::State, id);
        let mut keys = Vec::new();
        let mut expected = BTreeSet::new();
        for (id, deadline) in [("negative-a", -2), ("negative-b", -1)] {
            let key = key(id);
            index(store, kind, &key, deadline).await?;
            expected.insert(key.canonical());
            keys.push(key);
        }
        for number in 0..9 {
            let key = key(&format!("row-{number:03}"));
            index(store, kind, &key, 1000).await?;
            expected.insert(key.canonical());
            keys.push(key);
        }
        for number in 0..12 {
            let key = key(&format!("future-{number:03}"));
            index(store, kind, &key, 9000).await?;
            keys.push(key);
        }
        let first = store.scan_due_page_bounded(kind, 1000, None, 4).await?;
        assert_eq!(first.entries.len(), 4);
        assert!(first.examined <= 5);
        assert!(first.backend_requests <= 1 + 4_usize.div_ceil(100) + 4);
        let mut seen: BTreeSet<_> = first.entries.iter().map(|row| row.0.clone()).collect();
        let mut cursor = first.next_cursor;
        assert!(cursor.is_some());
        assert!(
            store
                .scan_due_page_bounded(kind, 1001, cursor.as_deref(), 3)
                .await
                .is_err()
        );
        let other = match kind {
            DueIndex::Timeout => DueIndex::ChainReady,
            DueIndex::ChainReady => DueIndex::Timeout,
        };
        assert!(
            store
                .scan_due_page_bounded(other, 1000, cursor.as_deref(), 3)
                .await
                .is_err()
        );

        // Delete the continuation witness and a returned row. Redis may revisit
        // the deadline bucket, but all remaining stable hints must be reached.
        assert!(!seen.contains(&key("row-002").canonical()));
        remove(store, kind, &key("row-002")).await?;
        expected.remove(&key("row-002").canonical());
        let visited = keys
            .iter()
            .find(|key| key.canonical() == first.entries[0].0)
            .unwrap();
        remove(store, kind, visited).await?;
        let boundary = keys
            .iter()
            .find(|key| key.canonical() == first.entries.last().unwrap().0)
            .unwrap();
        remove(store, kind, boundary).await?;
        index(store, kind, &key("row-006"), 9000).await?;
        expected.remove(&key("row-006").canonical());
        let behind = key("inserted-behind-cursor");
        index(store, kind, &behind, -5).await?;
        keys.push(behind.clone());
        for _ in 0..30 {
            let Some(after) = cursor else {
                break;
            };
            let page = store
                .scan_due_page_bounded(kind, 1000, Some(&after), 3)
                .await?;
            assert!(
                page.entries.len() <= 3
                    && page.examined <= 4
                    && page.backend_requests <= 1 + 3_usize.div_ceil(100) + 3
            );
            for (key, value) in page.entries {
                assert!(value.parse::<i64>().unwrap() <= 1000);
                seen.insert(key);
            }
            cursor = page.next_cursor;
        }
        assert!(cursor.is_none(), "stable due-index traversal must finish");
        assert_eq!(seen, expected);

        // Restart from the beginning to discover insertions behind the cursor.
        let mut cursor = None;
        let mut found = false;
        for _ in 0..30 {
            let page = store
                .scan_due_page_bounded(kind, 1000, cursor.as_deref(), 3)
                .await?;
            found |= page.entries.iter().any(|row| row.0 == behind.canonical());
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        assert!(found && cursor.is_none());
        let negative = store.scan_due_page_bounded(kind, -3, None, 3).await?;
        assert!(
            negative
                .entries
                .iter()
                .any(|row| row.0 == behind.canonical())
        );
        assert!(
            negative
                .entries
                .iter()
                .all(|(_, value)| value.parse::<i64>().unwrap() <= -3)
        );
        for key in keys {
            remove(store, kind, &key).await?;
        }
        let empty = store.scan_due_page_bounded(kind, 1000, None, 3).await?;
        assert!(empty.entries.is_empty() && empty.next_cursor.is_none());
        for limit in [0, 1001] {
            assert!(
                store
                    .scan_due_page_bounded(kind, 1000, None, limit)
                    .await
                    .is_err()
            );
        }
        assert!(
            store
                .scan_due_page_bounded(kind, 1000, Some("invalid"), 3)
                .await
                .is_err()
        );
    }
    Ok(())
}
