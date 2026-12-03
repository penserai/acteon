use crate::{DeleteWithReceipt, KeyKind, ObservedValue, StateError, StateKey, StateStore};

pub(super) async fn run(store: &dyn StateStore) -> Result<(), StateError> {
    expired_rows(store).await?;
    same_kind_and_aliases(store).await?;
    additional_fence(store).await?;
    let target = StateKey::new("delete-contract", "tenant", KeyKind::Chain, "target");
    let guard = StateKey::new("_system", "policies", KeyKind::Retention, "guard");
    let receipt = StateKey::new(
        "delete-contract",
        "tenant",
        KeyKind::Custom("receipt".into()),
        "receipt",
    );
    for key in [&target, &guard, &receipt] {
        store.delete(key).await?;
    }
    store.set(&target, "old", None).await?;
    store.set(&guard, "allow", None).await?;
    let request = DeleteWithReceipt {
        target: ObservedValue {
            key: &target,
            version: 1,
            value: "old",
        },
        guard: ObservedValue {
            key: &guard,
            version: 1,
            value: "allow",
        },
        receipt_key: &receipt,
        fence: None,
        receipt_value: "committed",
    };
    assert!(
        store
            .delete_with_receipt(DeleteWithReceipt {
                receipt_key: &target,
                ..request
            })
            .await
            .is_err()
    );
    assert!(
        !store
            .delete_with_receipt(DeleteWithReceipt {
                target: ObservedValue {
                    value: "different",
                    ..request.target
                },
                ..request
            })
            .await?
    );
    assert!(
        !store
            .delete_with_receipt(DeleteWithReceipt {
                guard: ObservedValue {
                    version: 2,
                    ..request.guard
                },
                ..request
            })
            .await?
    );
    // Recreating the guard with a restarted version must not pass the value fence.
    store.delete(&guard).await?;
    store.set(&guard, "hold", None).await?;
    assert!(!store.delete_with_receipt(request).await?);
    assert!(store.get(&receipt).await?.is_none());
    assert_eq!(store.get(&target).await?.as_deref(), Some("old"));
    store.delete(&guard).await?;
    store.set(&guard, "allow", None).await?;
    store.set(&receipt, "existing", None).await?;
    assert!(!store.delete_with_receipt(request).await?);
    assert_eq!(store.get(&receipt).await?.as_deref(), Some("existing"));
    store.delete(&receipt).await?;
    assert!(store.delete_with_receipt(request).await?);
    assert!(store.get(&target).await?.is_none());
    assert_eq!(
        store.get_versioned(&receipt).await?,
        Some(("committed".into(), 1))
    );
    assert_eq!(
        store.get_versioned(&guard).await?,
        Some(("allow".into(), 1))
    );
    assert!(
        store
            .scan_keys_by_kind(receipt.kind.clone())
            .await?
            .iter()
            .any(|(key, value)| key == &receipt.canonical() && value == "committed")
    );
    // A replay must not touch a newly created owner, including an identical one.
    store.set(&target, "old", None).await?;
    assert!(!store.delete_with_receipt(request).await?);
    assert_eq!(store.get(&target).await?.as_deref(), Some("old"));
    for key in [&target, &guard, &receipt] {
        store.delete(key).await?;
    }
    Ok(())
}

async fn additional_fence(store: &dyn StateStore) -> Result<(), StateError> {
    let target = StateKey::new("delete-fence", "tenant", KeyKind::Chain, "target");
    let guard = StateKey::new("delete-fence", "tenant", KeyKind::Retention, "guard");
    let fence = StateKey::new(
        "delete-fence",
        "tenant",
        KeyKind::Custom("sequence".into()),
        "fence",
    );
    let receipt = StateKey::new(
        "delete-fence",
        "tenant",
        KeyKind::Custom("receipt".into()),
        "receipt",
    );
    for key in [&target, &guard, &fence, &receipt] {
        store.delete(key).await?;
    }
    store.set(&target, "owner", None).await?;
    store.set(&guard, "allow", None).await?;
    // Use the numeric representation too (DynamoDB stores increment as N).
    store.increment(&fence, 1, None).await?;
    let (value, version) = store.get_versioned(&fence).await?.unwrap();
    let request = DeleteWithReceipt {
        target: ObservedValue {
            key: &target,
            version: 1,
            value: "owner",
        },
        guard: ObservedValue {
            key: &guard,
            version: 1,
            value: "allow",
        },
        fence: Some(ObservedValue {
            key: &fence,
            version,
            value: &value,
        }),
        receipt_key: &receipt,
        receipt_value: "sealed",
    };
    for key in [&target, &guard, &receipt] {
        assert!(
            store
                .delete_with_receipt(DeleteWithReceipt {
                    fence: Some(ObservedValue {
                        key,
                        version: 1,
                        value: "owner"
                    }),
                    ..request
                })
                .await
                .is_err()
        );
    }
    store.increment(&fence, 1, None).await?;
    assert!(!store.delete_with_receipt(request).await?);
    assert_eq!(store.get(&target).await?.as_deref(), Some("owner"));
    assert!(store.get(&receipt).await?.is_none());
    let (value, version) = store.get_versioned(&fence).await?.unwrap();
    let request = DeleteWithReceipt {
        fence: Some(ObservedValue {
            key: &fence,
            version,
            value: &value,
        }),
        ..request
    };
    reject_stale_fence(store, request).await?;
    store.increment(&fence, 3, None).await?;
    let observed = store.get_versioned(&fence).await?.unwrap();
    assert!(
        store
            .delete_with_receipt(DeleteWithReceipt {
                fence: Some(ObservedValue {
                    key: &fence,
                    version: observed.1,
                    value: &observed.0
                }),
                ..request
            })
            .await?
    );
    assert_eq!(store.get_versioned(&fence).await?, Some(observed));
    assert_eq!(store.get(&guard).await?.as_deref(), Some("allow"));
    assert!(store.get(&target).await?.is_none());
    assert_eq!(store.get(&receipt).await?.as_deref(), Some("sealed"));
    for key in [&target, &guard, &fence, &receipt] {
        store.delete(key).await?;
    }
    Ok(())
}

async fn reject_stale_fence(
    store: &dyn StateStore,
    request: DeleteWithReceipt<'_>,
) -> Result<(), StateError> {
    let observed = request.fence.expect("fence fixture");
    let fence = observed.key;
    let version = observed.version;
    // Exact raw value is also a fence when the revision is otherwise current.
    assert!(
        !store
            .delete_with_receipt(DeleteWithReceipt {
                fence: Some(ObservedValue {
                    key: fence,
                    version,
                    value: "wrong"
                }),
                ..request
            })
            .await?
    );
    store.delete(fence).await?;
    assert!(!store.delete_with_receipt(request).await?);
    store.set(fence, "expired", Some(super::SHORT_TTL)).await?;
    let (expired, version) = store.get_versioned(fence).await?.unwrap();
    tokio::time::sleep(super::SHORT_TTL_WAIT).await;
    assert!(
        !store
            .delete_with_receipt(DeleteWithReceipt {
                fence: Some(ObservedValue {
                    key: fence,
                    version,
                    value: &expired
                }),
                ..request
            })
            .await?
    );
    Ok(())
}

async fn expired_rows(store: &dyn StateStore) -> Result<(), StateError> {
    let target = StateKey::new("delete-expiry", "tenant", KeyKind::Chain, "target");
    let guard = StateKey::new("delete-expiry", "tenant", KeyKind::Retention, "guard");
    let receipt = StateKey::new(
        "delete-expiry",
        "tenant",
        KeyKind::Custom("receipt".into()),
        "receipt",
    );
    for key in [&target, &guard, &receipt] {
        store.delete(key).await?;
        store.set(key, "expired", Some(super::SHORT_TTL)).await?;
    }
    tokio::time::sleep(super::SHORT_TTL_WAIT).await;
    let request = DeleteWithReceipt {
        target: ObservedValue {
            key: &target,
            version: 1,
            value: "expired",
        },
        guard: ObservedValue {
            key: &guard,
            version: 1,
            value: "expired",
        },
        receipt_key: &receipt,
        fence: None,
        receipt_value: "new",
    };
    assert!(!store.delete_with_receipt(request).await?);
    store.set(&target, "expired", None).await?;
    let version = store.get_versioned(&target).await?.unwrap().1;
    let request = DeleteWithReceipt {
        target: ObservedValue {
            version,
            ..request.target
        },
        ..request
    };
    assert!(!store.delete_with_receipt(request).await?);
    // Numeric values use a distinct DynamoDB attribute representation.
    store.increment(&guard, 7, None).await?;
    let (value, version) = store.get_versioned(&guard).await?.unwrap();
    assert!(
        store
            .delete_with_receipt(DeleteWithReceipt {
                guard: ObservedValue {
                    value: &value,
                    version,
                    ..request.guard
                },
                ..request
            })
            .await?
    );
    assert_eq!(
        store.get_versioned(&receipt).await?,
        Some(("new".into(), 1))
    );
    for key in [&target, &guard, &receipt] {
        store.delete(key).await?;
    }
    Ok(())
}

async fn same_kind_and_aliases(store: &dyn StateStore) -> Result<(), StateError> {
    let target = StateKey::new("delete-alias", "tenant", KeyKind::Chain, "target");
    let alias = StateKey::new(
        "delete-alias",
        "tenant",
        KeyKind::Custom("chain".into()),
        "target",
    );
    let guard = StateKey::new("delete-alias", "tenant", KeyKind::Chain, "guard");
    let receipt = StateKey::new("delete-alias", "tenant", KeyKind::Chain, "receipt");
    for key in [&target, &guard, &receipt] {
        store.delete(key).await?;
    }
    store.set(&target, "", None).await?;
    store.set(&guard, "", None).await?;
    let request = DeleteWithReceipt {
        target: ObservedValue {
            key: &target,
            version: 1,
            value: "",
        },
        guard: ObservedValue {
            key: &guard,
            version: 1,
            value: "",
        },
        receipt_key: &receipt,
        fence: None,
        receipt_value: "",
    };
    assert!(
        store
            .delete_with_receipt(DeleteWithReceipt {
                receipt_key: &alias,
                ..request
            })
            .await
            .is_err()
    );
    assert!(store.delete_with_receipt(request).await?);
    assert_eq!(
        store.get_versioned(&receipt).await?,
        Some((String::new(), 1))
    );
    for key in [&target, &guard, &receipt] {
        store.delete(key).await?;
    }
    Ok(())
}
