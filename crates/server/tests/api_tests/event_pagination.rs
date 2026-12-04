use super::template_consistency::{replica, request};
use acteon_state::{KeyKind, StateKey, StateStore};
use acteon_state_memory::MemoryStateStore;
use axum::http::StatusCode;
use serde_json::{Value, json};
use std::sync::Arc;

fn fixture() -> Value {
    serde_json::from_str(include_str!(
        "../../../../clients/contract-fixtures/event-pagination.json"
    ))
    .unwrap()
}
fn path(query: &str, cursor: Option<&str>) -> String {
    let mut pairs = url::form_urlencoded::Serializer::new(query.to_owned());
    if let Some(cursor) = cursor {
        pairs.append_pair("cursor", cursor);
    }
    format!("/v1/events?{}", pairs.finish())
}

#[tokio::test]
async fn event_pages_bound_sparse_filter_work_and_survive_deleted_cursor_rows() {
    use acteon_state::testing::faults::{FaultStore, FaultTiming, ReadOperation};
    let store = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
    for n in 0..40 {
        let value = json!({"state": if n % 7 == 0 { "open" } else { "closed" }});
        store
            .set(
                &StateKey::new(
                    "default",
                    "default",
                    KeyKind::EventState,
                    format!("event:{n:03}"),
                ),
                &value.to_string(),
                None,
            )
            .await
            .unwrap();
    }
    store
        .set(
            &StateKey::new("default", "foreign", KeyKind::EventState, "foreign"),
            "open",
            None,
        )
        .await
        .unwrap();
    store
        .fail_next_read(
            KeyKind::EventState,
            ReadOperation::ScanScoped,
            FaultTiming::Before,
        )
        .unwrap();
    let (app, _) = replica(store.clone());
    let mut cursor = None;
    let mut fingerprints = Vec::new();
    let mut sparse = false;
    for attempt in 0..100 {
        let (status, page) = request(
            app.clone(),
            "GET",
            &path("limit=2&status=open", cursor.as_deref()),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{page}");
        let events = page["events"].as_array().unwrap();
        assert_eq!(page["count"], events.len());
        assert!(events.len() <= 2 && page["examined"].as_u64().unwrap() <= 3);
        sparse |= events.is_empty() && page["next_cursor"].is_string();
        for event in events {
            let fingerprint = event["fingerprint"].as_str().unwrap();
            fingerprints.push(fingerprint.to_owned());
            store
                .delete(&StateKey::new(
                    "default",
                    "default",
                    KeyKind::EventState,
                    fingerprint,
                ))
                .await
                .unwrap();
        }
        cursor = page["next_cursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            break;
        }
        assert!(attempt < 99);
    }
    assert!(sparse);
    assert_eq!(
        fingerprints,
        (0..40)
            .step_by(7)
            .map(|n| format!("event:{n:03}"))
            .collect::<Vec<_>>()
    );
    assert_eq!(store.consumed(), 0, "no full scoped scan");
}

#[tokio::test]
async fn event_cursor_binds_status_limit_and_scope() {
    let store = Arc::new(MemoryStateStore::new());
    for id in ["a", "b"] {
        store
            .set(
                &StateKey::new("default", "default", KeyKind::EventState, id),
                "open",
                None,
            )
            .await
            .unwrap();
    }
    let (app, _) = replica(store);
    let (_, first) = request(
        app.clone(),
        "GET",
        "/v1/events?limit=1&status=open",
        Value::Null,
    )
    .await;
    let cursor = first["next_cursor"].as_str().unwrap();
    for query in [
        "limit=2&status=open",
        "limit=1&status=closed",
        "limit=1&status=open&tenant=other",
    ] {
        assert_eq!(
            request(app.clone(), "GET", &path(query, Some(cursor)), Value::Null)
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
    }
    for query in ["limit=0", "limit=101", "cursor=bad"] {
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
            &path("limit=1&status=open", Some(cursor)),
            Value::Null
        )
        .await
        .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn event_pages_match_wire_fixture_and_preserve_legacy_states() {
    let store = Arc::new(MemoryStateStore::new());
    let expected = fixture()["page"].clone();
    let row = &expected["events"][0];
    store
        .set(
            &StateKey::new(
                "default",
                "default",
                KeyKind::EventState,
                row["fingerprint"].as_str().unwrap(),
            ),
            &row.to_string(),
            None,
        )
        .await
        .unwrap();
    let (app, _) = replica(store.clone());
    let (status, page) = request(app.clone(), "GET", "/v1/events", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page, expected);
    store
        .set(
            &StateKey::new("default", "default", KeyKind::EventState, "legacy:state"),
            "acknowledged",
            None,
        )
        .await
        .unwrap();
    let (_, page) = request(app, "GET", "/v1/events?status=acknowledged", Value::Null).await;
    assert_eq!(
        page["events"][0],
        json!({"fingerprint":"legacy:state","state":"acknowledged","action_type":null,"updated_at":null})
    );
}
