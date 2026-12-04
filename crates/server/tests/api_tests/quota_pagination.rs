use super::template_consistency::{replica, request};
use acteon_state::{KeyKind, StateKey, StateStore};
use acteon_state_memory::MemoryStateStore;
use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use std::sync::Arc;

fn fixture() -> Value {
    serde_json::from_str(include_str!(
        "../../../../clients/contract-fixtures/quota-pagination.json"
    ))
    .unwrap()
}

fn path(query: &str, cursor: Option<&str>) -> String {
    let mut pairs = url::form_urlencoded::Serializer::new(query.to_owned());
    if let Some(cursor) = cursor {
        pairs.append_pair("cursor", cursor);
    }
    format!("/v1/quotas?{}", pairs.finish())
}

pub(super) async fn collect(app: Router, query: &str, expect_sparse: bool) -> Value {
    let mut cursor = None;
    let mut quotas = Vec::new();
    let mut sparse = false;
    for attempt in 0..100 {
        let (status, page) = request(
            app.clone(),
            "GET",
            &path(query, cursor.as_deref()),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{page}");
        let rows = page["quotas"].as_array().unwrap();
        assert_eq!(page["count"], rows.len());
        if query.contains("limit=2") {
            assert!(page["examined"].as_u64().unwrap() <= 3);
            assert!(rows.len() <= 2);
        }
        sparse |= rows.is_empty()
            && !page["index_migration"].as_bool().unwrap()
            && page["next_cursor"].is_string();
        quotas.extend(rows.iter().cloned());
        cursor = page["next_cursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            assert!(
                !expect_sparse || sparse,
                "sparse filtered pages must continue"
            );
            return json!({"count":quotas.len(), "quotas":quotas});
        }
        assert!(attempt < 99, "discovery must finish");
    }
    unreachable!()
}

async fn seed(store: &dyn StateStore, n: usize, tenant: &str) {
    let mut policy = fixture()["page"]["quotas"][0].clone();
    policy["id"] = json!(format!("quota-{n:03}"));
    policy["tenant"] = json!(tenant);
    policy["provider"] = if n % 2 == 0 {
        json!("email")
    } else {
        Value::Null
    };
    policy["principal"] = if n % 3 == 0 {
        json!("alice")
    } else {
        Value::Null
    };
    store
        .set(
            &StateKey::new(
                "_system",
                "_quotas",
                KeyKind::Quota,
                policy["id"].as_str().unwrap(),
            ),
            &policy.to_string(),
            None,
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn quota_pages_discover_oversized_legacy_scopes_with_bounded_filter_and_offset_work() {
    use acteon_state::testing::faults::{FaultStore, FaultTiming, ReadOperation};
    let store = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
    for n in 0..40 {
        seed(store.as_ref(), n, "default").await;
    }
    seed(store.as_ref(), 40, "foreign").await;
    store
        .fail_next_read(
            KeyKind::Quota,
            ReadOperation::ScanByKind,
            FaultTiming::Before,
        )
        .unwrap();
    let (app, _) = replica(store.clone());
    let filtered = collect(
        app.clone(),
        "limit=2&offset=2&provider=email&principal=alice",
        true,
    )
    .await;
    let ids: Vec<_> = filtered["quotas"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        [
            "quota-012",
            "quota-018",
            "quota-024",
            "quota-030",
            "quota-036"
        ]
    );
    let all = collect(app.clone(), "limit=2", false).await;
    assert_eq!(
        all["count"], 40,
        "administrative discovery must exceed the 32-policy enforcement cap"
    );
    let generic = collect(app, "limit=2&provider=generic&principal=any", true).await;
    assert!(generic["count"].as_u64().unwrap() > 0);
    for quota in generic["quotas"].as_array().unwrap() {
        assert!(quota.get("provider").is_none() && quota.get("principal").is_none());
    }
    assert_eq!(store.consumed(), 0, "no unbounded global list");
}

#[tokio::test]
async fn quota_cursor_binds_filters_and_rejects_request_scope() {
    let store = Arc::new(MemoryStateStore::new());
    seed(store.as_ref(), 0, "default").await;
    let (app, _) = replica(store);
    let (_, first) = request(
        app.clone(),
        "GET",
        "/v1/quotas?limit=2&provider=email&principal=alice",
        Value::Null,
    )
    .await;
    let cursor = first["next_cursor"].as_str().unwrap();
    for query in [
        "limit=2&provider=generic&principal=alice",
        "limit=2&provider=email&principal=any",
        "limit=3&provider=email&principal=alice",
        "limit=2&offset=1&provider=email&principal=alice",
        "limit=2&provider=email&principal=alice&tenant=foreign",
    ] {
        let (status, _) =
            request(app.clone(), "GET", &path(query, Some(cursor)), Value::Null).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    for query in ["limit=0", "limit=101", "cursor=invalid"] {
        assert_eq!(
            request(app.clone(), "GET", &path(query, None), Value::Null)
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        request(
            app,
            "GET",
            &path("limit=2&provider=email&principal=alice", Some(cursor)),
            Value::Null
        )
        .await
        .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn quota_pages_consume_shared_wire_fixture_and_continue_after_deletion() {
    let store = Arc::new(MemoryStateStore::new());
    let expected = fixture()["page"].clone();
    let key = StateKey::new("_system", "_quotas", KeyKind::Quota, "quota-a");
    store
        .set(&key, &expected["quotas"][0].to_string(), None)
        .await
        .unwrap();
    let (app, _) = replica(store.clone());
    let mut cursor = None;
    for attempt in 0..10 {
        let (_, page) = request(
            app.clone(),
            "GET",
            &path("", cursor.as_deref()),
            Value::Null,
        )
        .await;
        cursor = page["next_cursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            assert_eq!(page, expected);
            break;
        }
        assert!(attempt < 9);
    }
    // Add indexed rows after migration, then remove the returned cursor row.
    for n in 0..3 {
        let id = format!("z-{n}");
        let mut row = expected["quotas"][0].clone();
        row["id"] = json!(id);
        let key = StateKey::new("_system", "_quotas", KeyKind::Quota, id);
        let raw = row.to_string();
        assert!(
            acteon_state::catalog_index::commit(
                store.as_ref(),
                &[acteon_state::ConditionalMutation {
                    key: &key,
                    condition: acteon_state::BatchCondition::Absent,
                    change: acteon_state::BatchChange::Put(&raw)
                }]
            )
            .await
            .unwrap()
        );
    }
    let (_, first) = request(app.clone(), "GET", "/v1/quotas?limit=1", Value::Null).await;
    assert_eq!(first["quotas"][0]["id"], "quota-a");
    store.delete(&key).await.unwrap();
    let (_, next) = request(
        app,
        "GET",
        &path("limit=1", first["next_cursor"].as_str()),
        Value::Null,
    )
    .await;
    assert_eq!(next["quotas"][0]["id"], "z-0");
    assert!(next["examined"].as_u64().unwrap() <= 2);
}
