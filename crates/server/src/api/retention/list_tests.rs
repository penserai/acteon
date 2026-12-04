use super::*;
use acteon_state::{StateStore, retention};
use acteon_state_memory::MemoryStateStore;
use serde_json::{Value, json};

fn params(limit: usize, offset: usize) -> ListRetentionParams {
    ListRetentionParams {
        namespace: None,
        tenant: None,
        limit,
        offset,
        cursor: None,
    }
}

fn fixture() -> Value {
    serde_json::from_str(include_str!(
        "../../../../../clients/contract-fixtures/retention-pagination.json"
    ))
    .unwrap()
}

async fn seed(store: &dyn StateStore, id: &str, tenant: &str) {
    let mut raw = fixture()["page"]["policies"][0].clone();
    raw["id"] = json!(id);
    raw["tenant"] = json!(tenant);
    // Legacy orphan: no scope pointer or discovery hint.
    store
        .set(&retention::policy_key(id), &raw.to_string(), None)
        .await
        .unwrap();
}

#[tokio::test]
async fn retention_pages_bound_work_preserve_offset_and_survive_deletion() {
    let store = MemoryStateStore::new();
    for n in 0..8 {
        seed(&store, &format!("policy-{n}"), "default").await;
    }
    seed(&store, "foreign", "other").await;
    let identity = CallerIdentity::anonymous();
    let mut query = params(2, 3);
    let mut found = Vec::new();
    let mut migrations = 0;
    let mut empty_offset = false;
    for _ in 0..30 {
        let result = list::page(&store, &identity, &query).await.unwrap();
        assert!(
            result.examined <= 3,
            "candidate limit plus native lookahead"
        );
        assert!(result.count <= 2);
        assert_eq!(result.count, result.policies.len());
        if result.index_migration {
            migrations += 1;
        } else if result.policies.is_empty() && result.next_cursor.is_some() {
            empty_offset = true;
        }
        for policy in result.policies {
            assert_eq!(policy.tenant, "default");
            found.push(policy.id.clone());
            // Deleting the last returned row must not invalidate its continuation.
            let observed = retention::load(&store, &policy.id).await.unwrap().unwrap();
            assert!(retention::delete_observed(&store, &observed).await.unwrap());
        }
        query.cursor = result.next_cursor;
        if query.cursor.is_none() {
            break;
        }
    }
    assert!(query.cursor.is_none(), "traversal completes");
    assert!(migrations > 1 && empty_offset);
    assert_eq!(
        found,
        (3..8).map(|n| format!("policy-{n}")).collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn retention_cursor_rejects_changed_query_or_credential_context() {
    let store = MemoryStateStore::new();
    seed(&store, "policy", "default").await;
    let identity = CallerIdentity::anonymous();
    let mut query = params(2, 0);
    query.cursor = list::page(&store, &identity, &query)
        .await
        .unwrap()
        .next_cursor;
    assert!(query.cursor.is_some());
    for change in ["scope", "id", "role", "method", "grants"] {
        let mut changed = identity.clone();
        match change {
            "scope" => changed.scope.tenant = "other".into(),
            "id" => changed.id = "other".into(),
            "role" => changed.role = crate::auth::role::Role::Viewer,
            "method" => changed.auth_method = "api_key".into(),
            _ => changed.grants[0].actions = vec!["send".into()],
        }
        assert_eq!(
            list::page(&store, &changed, &query)
                .await
                .unwrap_err()
                .status(),
            StatusCode::BAD_REQUEST,
            "{change}"
        );
    }
    query.limit = 1;
    assert_eq!(
        list::page(&store, &identity, &query)
            .await
            .unwrap_err()
            .status(),
        StatusCode::BAD_REQUEST
    );
    query.limit = 2;
    query.offset = 1;
    assert_eq!(
        list::page(&store, &identity, &query)
            .await
            .unwrap_err()
            .status(),
        StatusCode::BAD_REQUEST
    );
    query.offset = 0;
    for cursor in ["{}".to_owned(), "x".repeat(32_769)] {
        query.cursor = Some(cursor);
        assert_eq!(
            list::page(&store, &identity, &query)
                .await
                .unwrap_err()
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
    for limit in [0, 101, usize::MAX] {
        assert_eq!(
            list::page(&store, &identity, &params(limit, 0))
                .await
                .unwrap_err()
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
    let mut revoked = identity;
    revoked.grants.clear();
    assert_eq!(
        list::page(&store, &revoked, &params(2, 0))
            .await
            .unwrap_err()
            .status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn retention_pages_consume_wire_fixture_and_never_use_global_full_scan() {
    use acteon_state::testing::faults::{FaultStore, FaultTiming, ReadOperation};
    let store = FaultStore::new(std::sync::Arc::new(MemoryStateStore::new()));
    let expected = fixture()["page"].clone();
    store
        .set(
            &retention::policy_key("retention-a"),
            &expected["policies"][0].to_string(),
            None,
        )
        .await
        .unwrap();
    store
        .fail_next_read(
            acteon_state::KeyKind::Retention,
            ReadOperation::ScanByKind,
            FaultTiming::Before,
        )
        .unwrap();
    let mut query = params(100, 0);
    for attempt in 0..10 {
        let result = list::page(&store, &CallerIdentity::anonymous(), &query)
            .await
            .unwrap();
        if result.next_cursor.is_none() {
            assert_eq!(serde_json::to_value(result).unwrap(), expected);
            assert_eq!(store.consumed(), 0);
            return;
        }
        assert!(result.policies.is_empty());
        query.cursor = result.next_cursor;
        assert!(attempt < 9);
    }
}

#[tokio::test]
async fn retention_failed_lookup_is_unavailable_not_an_empty_success() {
    use acteon_state::testing::faults::{FaultStore, FaultTiming, ReadOperation};
    let store = FaultStore::new(std::sync::Arc::new(MemoryStateStore::new()));
    store
        .fail_next_read(
            acteon_state::KeyKind::Migration,
            ReadOperation::GetVersioned,
            FaultTiming::Before,
        )
        .unwrap();
    assert_eq!(
        list::page(&store, &CallerIdentity::anonymous(), &params(100, 0))
            .await
            .unwrap_err()
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[tokio::test]
async fn retention_sparse_page_continues_past_a_dangling_hint() {
    let store = MemoryStateStore::new();
    for id in ["a", "b", "c"] {
        seed(&store, id, "default").await;
    }
    let mut query = params(1, 0);
    for attempt in 0..10 {
        let result = list::page(&store, &CallerIdentity::anonymous(), &query)
            .await
            .unwrap();
        query.cursor = result.next_cursor;
        assert!(query.cursor.is_some());
        if !result.policies.is_empty() {
            assert_eq!(result.policies[0].id, "a");
            break;
        }
        assert!(attempt < 9);
    }
    // Model an orphan hint without using the normal atomic deletion owner.
    store.delete(&retention::policy_key("b")).await.unwrap();
    let sparse = list::page(&store, &CallerIdentity::anonymous(), &query)
        .await
        .unwrap();
    assert!(sparse.policies.is_empty() && sparse.next_cursor.is_some());
    assert!(!sparse.index_migration);
    assert!(sparse.examined <= 2);
    query.cursor = sparse.next_cursor;
    let last = list::page(&store, &CallerIdentity::anonymous(), &query)
        .await
        .unwrap();
    assert_eq!(last.policies[0].id, "c");
    assert!(last.next_cursor.is_none());
    let huge_offset = list::page(&store, &CallerIdentity::anonymous(), &params(1, usize::MAX))
        .await
        .unwrap();
    assert!(huge_offset.policies.is_empty() && huge_offset.next_cursor.is_some());
    assert!(huge_offset.examined <= 2);
}

#[tokio::test]
async fn retention_storage_deadline_bounds_a_stalled_page() {
    use acteon_state::testing::faults::{FaultStore, FaultTiming, ReadOperation};
    let store = FaultStore::new(std::sync::Arc::new(MemoryStateStore::new()));
    let (_reached, _resume) = store
        .pause_next_read(
            acteon_state::KeyKind::Migration,
            ReadOperation::GetVersioned,
            FaultTiming::Before,
        )
        .unwrap();
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        list::page(&store, &CallerIdentity::anonymous(), &params(100, 0)),
    )
    .await
    .expect("deadline must be enforced")
    .unwrap_err();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn retention_cursor_binding_remains_compatible_after_shared_pager_extraction() {
    use sha2::{Digest, Sha256};
    let store = MemoryStateStore::new();
    let identity = CallerIdentity::anonymous();
    let mut query = params(2, 0);
    query.cursor = list::page(&store, &identity, &query)
        .await
        .unwrap()
        .next_cursor;
    let cursor: Value = serde_json::from_str(query.cursor.as_deref().unwrap()).unwrap();
    // Pin the original retention domain and context order, independently of the
    // new shared pager's kind/filter context construction.
    let prior = json!([
        "retention-list-v1",
        identity.scope,
        identity.id,
        identity.principal,
        identity.auth_method,
        identity.role,
        identity.grants
    ]);
    assert_eq!(
        cursor["binding"],
        format!("{:x}", Sha256::digest(prior.to_string()))
    );
    assert!(list::page(&store, &identity, &query).await.is_ok());
}
