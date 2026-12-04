use crate::{
    BatchChange as Change, BatchCondition as Condition, ConditionalMutation as Mutation, KeyKind,
    StateError, StateKey, StateStore,
};

#[allow(clippy::too_many_lines)] // One lifecycle checks atomic creation, mutation, deletion and reuse.
pub(super) async fn run(store: &dyn StateStore) -> Result<(), StateError> {
    let scope = format!("batch-{}", uuid::Uuid::new_v4());
    let key = |id: &str| {
        StateKey::new(
            scope.as_str(),
            "tenant",
            KeyKind::Custom("atomic_batch".into()),
            id,
        )
    };
    let canonical = key("canonical");
    let index = key("index");
    let create = [
        Mutation {
            key: &canonical,
            condition: Condition::Absent,
            change: Change::Put("policy"),
        },
        Mutation {
            key: &index,
            condition: Condition::Absent,
            change: Change::Put("canonical"),
        },
    ];
    assert!(store.conditional_batch(&create).await?);
    assert_eq!(
        store.get_versioned(&canonical).await?,
        Some(("policy".into(), 1))
    );
    assert!(!store.conditional_batch(&create).await?);
    assert_eq!(
        store
            .scan_keys(&scope, "tenant", canonical.kind.clone(), None)
            .await?
            .len(),
        2
    );

    let partial = [
        Mutation {
            key: &canonical,
            condition: Condition::Matches {
                version: 1,
                value: "policy",
            },
            change: Change::Put("changed"),
        },
        Mutation {
            key: &index,
            condition: Condition::Matches {
                version: 1,
                value: "wrong value",
            },
            change: Change::Delete,
        },
    ];
    assert!(!store.conditional_batch(&partial).await?);
    assert_eq!(
        store.get_versioned(&canonical).await?,
        Some(("policy".into(), 1))
    );
    assert_eq!(store.get(&index).await?.as_deref(), Some("canonical"));

    let deletion = [
        Mutation {
            key: &canonical,
            condition: Condition::Matches {
                version: 1,
                value: "policy",
            },
            change: Change::Delete,
        },
        Mutation {
            key: &index,
            condition: Condition::Matches {
                version: 1,
                value: "canonical",
            },
            change: Change::Put("[]"),
        },
    ];
    assert!(store.conditional_batch(&deletion).await?);
    assert!(store.get(&canonical).await?.is_none());
    assert_eq!(store.get_versioned(&index).await?, Some(("[]".into(), 2)));
    let mut rows = Vec::new();
    let mut cursor = None;
    for turn in 0..10_000 {
        let page = store
            .scan_keys_page_bounded(
                &scope,
                "tenant",
                canonical.kind.clone(),
                None,
                cursor.as_deref(),
                10,
            )
            .await?;
        rows.extend(page.entries);
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
        assert!(turn < 9_999, "bounded discovery must converge");
    }
    assert_eq!(rows, vec![(index.canonical(), "[]".into())]);
    store.set(&canonical, "replacement", None).await?;
    assert!(
        !store.conditional_batch(&deletion).await?,
        "old value cannot delete a recreated ID"
    );
    assert_eq!(store.get(&canonical).await?.as_deref(), Some("replacement"));

    let absent_guard = key("absent-guard");
    let guard_batch = [
        Mutation {
            key: &absent_guard,
            condition: Condition::Absent,
            change: Change::Keep,
        },
        Mutation {
            key: &canonical,
            condition: Condition::Matches {
                version: 1,
                value: "replacement",
            },
            change: Change::Put("guarded"),
        },
    ];
    assert!(store.conditional_batch(&guard_batch).await?);
    assert!(
        store.get(&absent_guard).await?.is_none(),
        "absence reservation must not escape commit"
    );
    store.set(&absent_guard, "present", None).await?;
    let blocked = [
        guard_batch[0],
        Mutation {
            key: &canonical,
            condition: Condition::Matches {
                version: 2,
                value: "guarded",
            },
            change: Change::Put("blocked"),
        },
    ];
    assert!(!store.conditional_batch(&blocked).await?);
    assert_eq!(store.get(&canonical).await?.as_deref(), Some("guarded"));

    let duplicate = [create[0], create[0]];
    assert!(store.conditional_batch(&duplicate).await.is_err());
    assert!(store.conditional_batch(&[]).await.is_err());
    let alias = StateKey::new(
        scope.as_str(),
        "tenant",
        KeyKind::Custom(canonical.kind.as_str().into()),
        "canonical",
    );
    assert!(
        store
            .conditional_batch(&[
                create[0],
                Mutation {
                    key: &alias,
                    ..create[0]
                }
            ])
            .await
            .is_err()
    );
    let too_many_keys: Vec<_> = (0..=crate::batch::MAX_BATCH_KEYS)
        .map(|i| key(&format!("too-many-{i}")))
        .collect();
    let too_many: Vec<_> = too_many_keys
        .iter()
        .map(|key| Mutation {
            key,
            condition: Condition::Absent,
            change: Change::Put("value"),
        })
        .collect();
    assert!(store.conditional_batch(&too_many).await.is_err());
    assert!(store.get(&too_many_keys[0]).await?.is_none());

    ttl_contract(store, &key("ttl-keep"), &key("ttl-replaced")).await?;
    concurrent_index_writers(
        store,
        &key("contended-index"),
        &key("writer-a"),
        &key("writer-b"),
    )
    .await?;
    for (raw, _) in store
        .scan_keys(&scope, "tenant", canonical.kind.clone(), None)
        .await?
    {
        // Keys belong to this unique test scope only.
        let id = raw
            .strip_prefix(&format!("{scope}:tenant:{}:", canonical.kind))
            .expect("canonical key");
        store.delete(&key(id)).await?;
    }
    Ok(())
}

async fn ttl_contract(
    store: &dyn StateStore,
    keep: &StateKey,
    replaced: &StateKey,
) -> Result<(), StateError> {
    let ttl = std::time::Duration::from_secs(3);
    store.set(keep, "live", Some(ttl)).await?;
    store.set(replaced, "old", Some(ttl)).await?;
    assert!(
        store
            .conditional_batch(&[
                Mutation {
                    key: keep,
                    condition: Condition::Matches {
                        version: 1,
                        value: "live"
                    },
                    change: Change::Keep
                },
                Mutation {
                    key: replaced,
                    condition: Condition::Matches {
                        version: 1,
                        value: "old"
                    },
                    change: Change::Put("permanent")
                },
            ])
            .await?
    );
    tokio::time::sleep(ttl + std::time::Duration::from_millis(1100)).await;
    assert!(store.get(keep).await?.is_none(), "Keep must retain expiry");
    assert_eq!(store.get(replaced).await?.as_deref(), Some("permanent"));
    assert!(
        store
            .conditional_batch(&[Mutation {
                key: keep,
                condition: Condition::Absent,
                change: Change::Put("renewed")
            },])
            .await?
    );
    assert_eq!(
        store.get_versioned(keep).await?,
        Some(("renewed".into(), 1))
    );
    Ok(())
}

async fn concurrent_index_writers(
    store: &dyn StateStore,
    index: &StateKey,
    a: &StateKey,
    b: &StateKey,
) -> Result<(), StateError> {
    store.set(index, "empty", None).await?;
    let batch_a = [
        Mutation {
            key: a,
            condition: Condition::Absent,
            change: Change::Put("a"),
        },
        Mutation {
            key: index,
            condition: Condition::Matches {
                version: 1,
                value: "empty",
            },
            change: Change::Put("a"),
        },
    ];
    let batch_b = [
        Mutation {
            key: b,
            change: Change::Put("b"),
            ..batch_a[0]
        },
        Mutation {
            change: Change::Put("b"),
            ..batch_a[1]
        },
    ];
    let (a_won, b_won) = tokio::join!(
        store.conditional_batch(&batch_a),
        store.conditional_batch(&batch_b)
    );
    let (a_won, b_won) = (a_won?, b_won?);
    assert_ne!(a_won, b_won, "only one index owner can commit");
    assert_eq!(store.get(a).await?.is_some(), a_won);
    assert_eq!(store.get(b).await?.is_some(), b_won);
    assert_eq!(
        store.get(index).await?.as_deref(),
        Some(if a_won { "a" } else { "b" })
    );
    Ok(())
}
