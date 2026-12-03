use crate::{
    KeyKind, StateError, StateKey, StateStore,
    repair::{RepairQueue, RepairScope},
};

pub(super) async fn run(store: &dyn StateStore) -> Result<(), StateError> {
    let queue = RepairQueue::new("conformance")?;
    let scope = RepairScope {
        namespace: "repair-test".into(),
        tenant: "tenant-a".into(),
    };
    let other = RepairScope {
        namespace: "repair-test".into(),
        tenant: "tenant-b".into(),
    };
    let key = StateKey::new(
        scope.namespace.as_str(),
        scope.tenant.as_str(),
        KeyKind::Chain,
        "same-record",
    );
    queue.enqueue(store, key.clone(), 1, 10).await?;
    let first_rows = pending(&queue, store, &scope).await?;
    assert_eq!(first_rows.len(), 1);
    let first_key = &first_rows[0].0;
    let first = queue.load(store, &scope, first_key).await?.unwrap();
    assert_eq!(first.ticket.record, key);
    assert!(queue.acknowledge(store, &first).await?);
    // A new generation can again have store revision 1, but never the old key.
    queue.enqueue(store, key, 2, 20).await?;
    assert!(!queue.acknowledge(store, &first).await?);
    let second_rows = pending(&queue, store, &scope).await?;
    assert_eq!(second_rows.len(), 1);
    assert_ne!(second_rows[0].0, *first_key);
    let second = queue.load(store, &scope, &second_rows[0].0).await?.unwrap();
    assert_eq!(second.ticket.record_version, 2);
    assert_eq!(second.ticket.created_at_ms, 20);
    assert!(queue.load(store, &other, &second_rows[0].0).await.is_err());
    assert!(
        RepairQueue::new("another")?
            .acknowledge(store, &second)
            .await
            .is_err()
    );
    corrupt_ticket_is_not_redirected(&queue, store, &scope, &second_rows[0]).await?;
    let second = queue.load(store, &scope, &second_rows[0].0).await?.unwrap();

    queue
        .enqueue(
            store,
            StateKey::new(
                other.namespace.as_str(),
                other.tenant.as_str(),
                KeyKind::Chain,
                "other-record",
            ),
            1,
            30,
        )
        .await?;
    assert_eq!(pending(&queue, store, &other).await?.len(), 1);
    assert_eq!(pending(&queue, store, &scope).await?.len(), 1);
    let mut after = None;
    let mut scopes = Vec::new();
    for _ in 0..10_000 {
        let page = queue.scopes_page(store, after.as_deref(), 8).await?;
        for (key, raw) in page.entries {
            assert!(queue.decode_scope(&format!("wrong:{key}"), &raw).is_err());
            let decoded = queue.decode_scope(&key, &raw)?;
            let stored_key = stored_key(&key);
            store.set(&stored_key, "corrupt", None).await?;
            queue.register_scope(store, &decoded).await?;
            assert_eq!(
                queue.decode_scope(&key, &store.get(&stored_key).await?.unwrap())?,
                decoded
            );
            scopes.push(decoded);
        }
        after = page.next_cursor;
        if after.is_none() {
            break;
        }
    }
    assert!(after.is_none(), "catalog traversal did not finish");
    scopes.sort();
    assert_eq!(scopes, vec![scope.clone(), other.clone()]);
    assert!(queue.acknowledge(store, &second).await?);
    assert_eq!(
        pending(&queue, store, &scope).await?,
        [] as [(String, String); 0]
    );
    retirement_restores_discovery(&queue, store, &scope, &other).await
}

async fn retirement_restores_discovery(
    queue: &RepairQueue,
    store: &dyn StateStore,
    scope: &RepairScope,
    other: &RepairScope,
) -> Result<(), StateError> {
    assert!(!queue.retire_empty_scope(store, other).await?);
    assert!(queue.retire_empty_scope(store, scope).await?);
    // Later producers recreate discovery after explicit empty-scope cleanup.
    queue
        .enqueue(
            store,
            StateKey::new(
                scope.namespace.as_str(),
                scope.tenant.as_str(),
                KeyKind::Chain,
                "later",
            ),
            1,
            40,
        )
        .await?;
    assert!(!queue.retire_empty_scope(store, scope).await?);
    assert_eq!(pending(queue, store, scope).await?.len(), 1);
    let mut after = None;
    for _ in 0..10_000 {
        let page = queue.scopes_page(store, after.as_deref(), 8).await?;
        if page
            .entries
            .iter()
            .any(|(key, raw)| queue.decode_scope(key, raw).ok().as_ref() == Some(scope))
        {
            return Ok(());
        }
        after = page.next_cursor;
        if after.is_none() {
            break;
        }
    }
    panic!("new producer did not restore scope discovery");
}

async fn corrupt_ticket_is_not_redirected(
    queue: &RepairQueue,
    store: &dyn StateStore,
    scope: &RepairScope,
    row: &(String, String),
) -> Result<(), StateError> {
    let original = queue.load(store, scope, &row.0).await?.unwrap();
    let mut corrupt = original.ticket.clone();
    corrupt.record.tenant = "foreign".into();
    let key = stored_key(&row.0);
    store
        .set(&key, &serde_json::to_string(&corrupt).unwrap(), None)
        .await?;
    assert!(queue.load(store, scope, &row.0).await.is_err());
    assert!(!queue.acknowledge(store, &original).await?);
    store.set(&key, &row.1, None).await?;
    assert!(
        !queue.acknowledge(store, &original).await?,
        "stale revision cannot acknowledge changed data"
    );
    let before_audit = queue.load(store, scope, &row.0).await?.unwrap();
    assert!(queue.restore_ticket_scope(store, &row.0, &row.1).await?);
    assert!(
        !queue.acknowledge(store, &before_audit).await?,
        "index refresh fences an already loaded acknowledgement"
    );
    Ok(())
}

fn stored_key(canonical: &str) -> StateKey {
    let parts: Vec<_> = canonical.splitn(4, ':').collect();
    StateKey::new(
        parts[0],
        parts[1],
        KeyKind::Custom(parts[2].into()),
        parts[3],
    )
}

async fn pending(
    queue: &RepairQueue,
    store: &dyn StateStore,
    scope: &RepairScope,
) -> Result<Vec<(String, String)>, StateError> {
    let mut rows = Vec::new();
    let mut after = None;
    for _ in 0..10_000 {
        let page = queue
            .pending_page(store, scope, after.as_deref(), 8)
            .await?;
        rows.extend(page.entries);
        after = page.next_cursor;
        if after.is_none() {
            return Ok(rows);
        }
    }
    panic!("pending repair traversal did not finish");
}
