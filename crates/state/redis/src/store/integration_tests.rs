use super::*;
use crate::config::RedisConfig;

fn test_config() -> RedisConfig {
    RedisConfig {
        url: std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".to_string()),
        prefix: format!("acteon-test-{}", uuid::Uuid::new_v4()),
        ..RedisConfig::default()
    }
}

#[tokio::test]
async fn repair_hints_are_immediate_and_lost_indexes_recover_through_bounded_audit() {
    use acteon_state::repair::{RepairQueue, RepairScope};
    let config = test_config();
    let store = RedisStateStore::new(&config).unwrap();
    let queue = RepairQueue::new("hint_test").unwrap();
    let scope = RepairScope {
        namespace: "ns".into(),
        tenant: "tenant".into(),
    };
    let kind = KeyKind::Custom("repair_hint_test".into());
    for version in 1..=2 {
        queue
            .enqueue(
                &store,
                StateKey::new("ns", "tenant", KeyKind::Chain, "chain"),
                version,
                0,
            )
            .await
            .unwrap();
    }
    let first = queue.pending_page(&store, &scope, None, 1).await.unwrap();
    assert_eq!(first.entries.len(), 1);
    assert_eq!(first.backend_requests, 1);
    assert!(!first.index_migration);
    assert_eq!(first.examined, 2);
    assert!(first.next_cursor.is_some());
    // Hint cursors cannot weaken an authoritative scan's completeness contract.
    assert!(
        store
            .scan_keys_page_bounded(
                "ns",
                "tenant",
                kind.clone(),
                None,
                first.next_cursor.as_deref(),
                1
            )
            .await
            .is_err()
    );
    let catalog = queue.scopes_page(&store, None, 8).await.unwrap();
    assert_eq!(catalog.entries.len(), 1);
    assert_eq!(catalog.backend_requests, 1);
    let mut conn = store.conn().await.unwrap();
    let complete: bool = conn
        .exists(store.ordered_index_marker("ns", "tenant", &kind))
        .await
        .unwrap();
    assert!(
        !complete,
        "serving hints must not mark an incomplete canonical index complete"
    );
    let _: (usize, usize) = redis::pipe()
        .del(store.ordered_index_for_scope("ns", "tenant", &kind))
        .del(format!("{}:{}:h", config.prefix, catalog.entries[0].0))
        .query_async(&mut conn)
        .await
        .unwrap();
    assert!(
        queue
            .pending_page(&store, &scope, None, 8)
            .await
            .unwrap()
            .entries
            .is_empty()
    );
    assert!(
        queue
            .scopes_page(&store, None, 8)
            .await
            .unwrap()
            .entries
            .is_empty()
    );
    // The slow audit uses the stronger API and restores discovery from durable
    // tickets. It neither creates another ticket nor performs a domain effect.
    let mut cursor = None;
    let mut restored = 0;
    for _ in 0..10_000 {
        let page = queue
            .audit_page(&store, cursor.as_deref(), 64)
            .await
            .unwrap();
        for (key, raw) in page.entries {
            restored += usize::from(
                queue
                    .restore_ticket_scope(&store, &key, &raw)
                    .await
                    .unwrap(),
            );
        }
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert!(cursor.is_none());
    assert_eq!(restored, 2);
    assert_eq!(
        queue
            .scopes_page(&store, None, 8)
            .await
            .unwrap()
            .entries
            .len(),
        1
    );
    let pending = queue.pending_page(&store, &scope, None, 8).await.unwrap();
    assert_eq!(pending.entries.len(), 2);
    assert_eq!(pending.backend_requests, 1);
    assert!(pending.entries.iter().any(|row| row == &first.entries[0]));
}

#[tokio::test]
async fn store_conformance() {
    let mut config = test_config();
    // Physical key prefixes, as well as canonical components, are literal.
    config.prefix.push_str("[ab]*?\\prefix");
    let store = RedisStateStore::new(&config).expect("pool creation should succeed");
    acteon_state::testing::run_store_conformance_tests(&store)
        .await
        .expect("conformance tests should pass");
    acteon_state::testing::run_bounded_scan_conformance_tests(&store)
        .await
        .unwrap();
}

#[tokio::test]
async fn legacy_page_bootstrap_does_not_hold_a_connection_while_rebuilding() {
    let store = RedisStateStore::new(&RedisConfig {
        pool_size: 1,
        ..test_config()
    })
    .unwrap();
    store
        .set(
            &StateKey::new("ns", "tenant", KeyKind::State, "one"),
            "one",
            None,
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        assert_eq!(
            store
                .scan_keys_page("ns", "tenant", KeyKind::State, None, None, 1)
                .await
                .unwrap()
                .entries
                .len(),
            1
        );
        assert_eq!(
            store
                .scan_keys_by_kind_page(KeyKind::State, None, 1)
                .await
                .unwrap()
                .entries
                .len(),
            1
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn recreated_partial_index_cannot_inherit_an_old_completion_marker() {
    let store = RedisStateStore::new(&test_config()).unwrap();
    let kind = KeyKind::Custom("index-loss-generation".into());
    for id in ["a", "b", "c"] {
        store
            .set(&StateKey::new("ns", "tenant", kind.clone(), id), id, None)
            .await
            .unwrap();
    }
    for scoped in [true, false] {
        // Establish a complete index and its marker.
        if scoped {
            store
                .scan_keys_page("ns", "tenant", kind.clone(), None, None, 8)
                .await
                .unwrap();
        } else {
            store
                .scan_keys_by_kind_page(kind.clone(), None, 8)
                .await
                .unwrap();
        }
        let index = if scoped {
            store.ordered_index_for_scope("ns", "tenant", &kind)
        } else {
            store.ordered_kind_index(&kind)
        };
        let mut conn = store.conn().await.unwrap();
        let _: usize = conn.del(index).await.unwrap();
        // A normal write recreates an index containing just this new row.
        // The old completion marker still exists outside the deleted ZSET.
        store
            .set(&StateKey::new("ns", "tenant", kind.clone(), "z"), "z", None)
            .await
            .unwrap();
        let first = if scoped {
            store
                .scan_keys_page_bounded("ns", "tenant", kind.clone(), None, None, 8)
                .await
                .unwrap()
        } else {
            store
                .scan_keys_by_kind_page_bounded(kind.clone(), None, 8)
                .await
                .unwrap()
        };
        assert!(
            first.index_migration,
            "a partial recreation must trigger discovery"
        );
        let mut cursor = first.next_cursor;
        let mut rows = Vec::new();
        for _ in 0..10_000 {
            let page = if scoped {
                store
                    .scan_keys_page_bounded(
                        "ns",
                        "tenant",
                        kind.clone(),
                        None,
                        cursor.as_deref(),
                        64,
                    )
                    .await
                    .unwrap()
            } else {
                store
                    .scan_keys_by_kind_page_bounded(kind.clone(), cursor.as_deref(), 64)
                    .await
                    .unwrap()
            };
            rows.extend(page.entries);
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        assert!(cursor.is_none());
        rows.sort();
        assert_eq!(
            rows.iter()
                .map(|(_, value)| value.as_str())
                .collect::<Vec<_>>(),
            ["a", "b", "c", "z"]
        );
    }
}

#[tokio::test]
async fn bounded_index_discovery_survives_loss_and_legacy_readers() {
    let store = RedisStateStore::new(&test_config()).unwrap();
    let kind = KeyKind::Custom("bounded-legacy".into());
    let mut conn = store.conn().await.unwrap();
    for number in 0..64 {
        let key = StateKey::new("ns", "tenant", kind.clone(), format!("key-{number:03}"));
        let _: () = conn.set(store.string_key(&key), key.id).await.unwrap();
    }
    let first = store
        .scan_keys_page_bounded("ns", "tenant", kind.clone(), None, None, 1)
        .await
        .unwrap();
    assert!(first.index_migration);
    assert!(first.entries.is_empty());
    let marker = store.ordered_index_marker("ns", "tenant", &kind);
    assert!(!conn.exists::<_, bool>(&marker).await.unwrap());
    // Lose the partial index and continue with the old build's cursor.
    let _: usize = conn
        .del(store.ordered_index_for_scope("ns", "tenant", &kind))
        .await
        .unwrap();
    let next = store
        .scan_keys_page_bounded(
            "ns",
            "tenant",
            kind.clone(),
            None,
            first.next_cursor.as_deref(),
            1,
        )
        .await
        .unwrap();
    assert!(next.index_migration);
    assert!(next.entries.is_empty());
    assert!(!conn.exists::<_, bool>(&marker).await.unwrap());
    // An ordinary reader must backfill, never accept the partial index.
    let legacy = store
        .scan_keys_page("ns", "tenant", kind.clone(), None, None, 100)
        .await
        .unwrap();
    assert_eq!(legacy.entries.len(), 64);
    let mut cursor = next.next_cursor;
    let mut observed = std::collections::BTreeSet::new();
    loop {
        let page = store
            .scan_keys_page_bounded("ns", "tenant", kind.clone(), None, cursor.as_deref(), 7)
            .await
            .unwrap();
        assert!(!page.index_migration);
        assert!(page.examined <= 8);
        for (key, _) in page.entries {
            assert!(observed.insert(key));
        }
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(observed.len(), 64);
}

#[tokio::test]
async fn bounded_pages_prune_expired_hints_without_refilling() {
    let store = RedisStateStore::new(&test_config()).unwrap();
    let mut conn = store.conn().await.unwrap();
    let mut keys = Vec::new();
    for number in 0..64 {
        let key = StateKey::new(
            "ns",
            "tenant",
            KeyKind::State,
            format!("expired-{number:03}"),
        );
        store.set(&key, "expired", None).await.unwrap();
        keys.push(key);
    }
    store
        .set(
            &StateKey::new("ns", "tenant", KeyKind::State, "live"),
            "live",
            None,
        )
        .await
        .unwrap();
    store
        .scan_keys_page("ns", "tenant", KeyKind::State, None, None, 1)
        .await
        .unwrap();
    store
        .scan_keys_by_kind_page(KeyKind::State, None, 1)
        .await
        .unwrap();
    for key in &keys {
        let _: bool = conn.pexpire(store.hash_key(key), 0).await.unwrap();
    }
    for scoped in [true, false] {
        let page = if scoped {
            store
                .scan_keys_page_bounded("ns", "tenant", KeyKind::State, None, None, 16)
                .await
                .unwrap()
        } else {
            store
                .scan_keys_by_kind_page_bounded(KeyKind::State, None, 16)
                .await
                .unwrap()
        };
        assert!(!page.index_migration);
        assert!(page.entries.is_empty());
        assert!(page.next_cursor.is_some());
        assert!(page.examined <= 17);
        assert_eq!(page.backend_requests, 2);
    }
    store.set(&keys[0], "renewed", None).await.unwrap();
    let page = store
        .scan_keys_page_bounded("ns", "tenant", KeyKind::State, None, None, 16)
        .await
        .unwrap();
    assert!(page.entries.iter().any(|(_, value)| value == "renewed"));
}

#[tokio::test]
async fn ordered_pages_backfill_legacy_rows_and_track_mutations() {
    let store = RedisStateStore::new(&test_config()).unwrap();
    let keys = ["c", "a", "b"].map(|id| {
        StateKey::new(
            "page-ns",
            "page-tenant",
            KeyKind::Custom("journal".into()),
            id,
        )
    });
    let mut conn = store.conn().await.unwrap();
    for key in &keys {
        let _: () = conn
            .set(store.string_key(key), key.id.as_str())
            .await
            .unwrap();
    }
    let first = store
        .scan_keys_page(
            "page-ns",
            "page-tenant",
            KeyKind::Custom("journal".into()),
            None,
            None,
            2,
        )
        .await
        .unwrap();
    assert_eq!(
        first
            .entries
            .iter()
            .map(|(_, value)| value.as_str())
            .collect::<Vec<_>>(),
        ["a", "b"]
    );
    assert!(first.next_cursor.is_some());
    let second = store
        .scan_keys_page(
            "page-ns",
            "page-tenant",
            KeyKind::Custom("journal".into()),
            None,
            first.next_cursor.as_deref(),
            2,
        )
        .await
        .unwrap();
    assert_eq!(second.entries[0].1, "c");
    assert!(second.next_cursor.is_none());

    let added = StateKey::new(
        "page-ns",
        "page-tenant",
        KeyKind::Custom("journal".into()),
        "d",
    );
    store.set(&added, "d", None).await.unwrap();
    store.delete(&keys[0]).await.unwrap();
    let page = store
        .scan_keys_page(
            "page-ns",
            "page-tenant",
            KeyKind::Custom("journal".into()),
            None,
            None,
            10,
        )
        .await
        .unwrap();
    assert_eq!(
        page.entries
            .iter()
            .map(|(_, value)| value.as_str())
            .collect::<Vec<_>>(),
        ["a", "b", "d"]
    );
}

#[tokio::test]
async fn conditional_delete_preserves_conflicting_legacy_values_and_removes_shadows() {
    let store = RedisStateStore::new(&test_config()).unwrap();
    let key = StateKey::new("ns", "tenant", KeyKind::Chain, "delete-legacy");
    let mut conn = store.conn().await.unwrap();
    let _: () = conn
        .set_ex(store.string_key(&key), "legacy", 30)
        .await
        .unwrap();
    let before: i64 = conn.pttl(store.string_key(&key)).await.unwrap();
    assert!(!store.compare_and_delete(&key, 2).await.unwrap());
    assert!(
        !store
            .compare_and_delete_value(&key, 1, "different")
            .await
            .unwrap()
    );
    let after: i64 = conn.pttl(store.string_key(&key)).await.unwrap();
    assert!(after > 0 && after <= before);
    assert_eq!(
        conn.get::<_, String>(store.string_key(&key)).await.unwrap(),
        "legacy"
    );
    assert!(
        store
            .compare_and_delete_value(&key, 1, "legacy")
            .await
            .unwrap()
    );
    assert!(store.get(&key).await.unwrap().is_none());

    store.set(&key, "current", None).await.unwrap();
    let _: () = conn.set(store.string_key(&key), "shadow").await.unwrap();
    assert!(
        !store
            .compare_and_delete_value(&key, 1, "shadow")
            .await
            .unwrap()
    );
    assert_eq!(
        conn.hget::<_, _, String>(store.hash_key(&key), "v")
            .await
            .unwrap(),
        "current"
    );
    assert_eq!(
        conn.get::<_, String>(store.string_key(&key)).await.unwrap(),
        "shadow"
    );
    assert!(store.compare_and_delete(&key, 1).await.unwrap());
    assert!(!conn.exists::<_, bool>(store.hash_key(&key)).await.unwrap());
    assert!(
        !conn
            .exists::<_, bool>(store.string_key(&key))
            .await
            .unwrap()
    );
    assert!(!store.compare_and_delete(&key, 1).await.unwrap());
}

#[tokio::test]
async fn legacy_read_promotes_value_and_preserves_remaining_expiry() {
    let store = RedisStateStore::new(&test_config()).unwrap();
    let key = StateKey::new("ns", "tenant", KeyKind::Dedup, "legacy");
    let mut conn = store.conn().await.unwrap();
    let _: () = conn
        .set_ex(store.string_key(&key), "original", 30)
        .await
        .unwrap();
    let before: i64 = conn.pttl(store.string_key(&key)).await.unwrap();

    assert_eq!(
        store.get_versioned(&key).await.unwrap(),
        Some(("original".into(), 1))
    );
    let after: i64 = conn.pttl(store.hash_key(&key)).await.unwrap();
    assert!(after > 0 && after <= before);
    assert!(
        !conn
            .exists::<_, bool>(store.string_key(&key))
            .await
            .unwrap()
    );
    assert_eq!(
        store
            .compare_and_swap(&key, 1, "replacement", None)
            .await
            .unwrap(),
        CasResult::Ok
    );
    assert_eq!(conn.pttl::<_, i64>(store.hash_key(&key)).await.unwrap(), -1);
    store.delete(&key).await.unwrap();
}

#[tokio::test]
async fn legacy_cas_conflict_preserves_value_and_success_removes_shadow() {
    let store = RedisStateStore::new(&test_config()).unwrap();
    let key = StateKey::new("ns", "tenant", KeyKind::Dedup, "legacy-cas");
    let mut conn = store.conn().await.unwrap();
    let _: () = conn
        .set_ex(store.string_key(&key), "original", 30)
        .await
        .unwrap();
    assert!(matches!(
        store
            .compare_and_swap(&key, 0, "stale", None)
            .await
            .unwrap(),
        CasResult::Conflict { .. }
    ));
    assert_eq!(
        conn.get::<_, String>(store.string_key(&key)).await.unwrap(),
        "original"
    );
    assert!(conn.pttl::<_, i64>(store.string_key(&key)).await.unwrap() > 0);
    assert_eq!(
        store
            .compare_and_swap(&key, 1, "replacement", None)
            .await
            .unwrap(),
        CasResult::Ok
    );
    assert!(
        !conn
            .exists::<_, bool>(store.string_key(&key))
            .await
            .unwrap()
    );
    assert_eq!(
        store.get_versioned(&key).await.unwrap(),
        Some(("replacement".into(), 2))
    );
    store.delete(&key).await.unwrap();
    assert!(matches!(
        store
            .compare_and_swap(&key, 0, "resurrected", None)
            .await
            .unwrap(),
        CasResult::Conflict { .. }
    ));
}

#[tokio::test]
async fn legacy_shadow_cannot_reappear_after_hash_expiry() {
    let store = RedisStateStore::new(&test_config()).unwrap();
    let key = StateKey::new("ns", "tenant", KeyKind::Dedup, "shadow");
    let mut conn = store.conn().await.unwrap();
    store
        .set(&key, "terminal", Some(Duration::from_secs(1)))
        .await
        .unwrap();
    // Reproduce the dual representation left by older CAS implementations.
    let _: () = conn.set(store.string_key(&key), "original").await.unwrap();
    assert_eq!(store.get(&key).await.unwrap().as_deref(), Some("terminal"));
    assert!(
        !conn
            .exists::<_, bool>(store.string_key(&key))
            .await
            .unwrap()
    );
    tokio::time::sleep(Duration::from_millis(1300)).await;
    assert_eq!(store.get(&key).await.unwrap(), None);
}
