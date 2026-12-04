use super::template_consistency::{replica, request};
use acteon_state::{KeyKind, StateKey, StateStore};
use acteon_state_memory::MemoryStateStore;
use axum::http::StatusCode;
use serde_json::{Value, json};
use std::sync::Arc;

fn encode_cursor_path(base: &str, query: &str, cursor: Option<&str>) -> String {
    let mut pairs = url::form_urlencoded::Serializer::new(query.to_owned());
    if let Some(cursor) = cursor {
        pairs.append_pair("cursor", cursor);
    }
    format!("{base}?{}", pairs.finish())
}

#[tokio::test]
async fn silence_and_time_interval_pages_bind_filters_and_continue() {
    let store = Arc::new(MemoryStateStore::new());
    let (app, _) = replica(store.clone());

    for i in 0..5 {
        let body = json!({
            "matchers": [{"name": "alert", "value": format!("a-{i}"), "op": "equal"}],
            "duration_seconds": 3600,
            "comment": format!("silence-{i}")
        });
        let (status, _) = request(app.clone(), "POST", "/v1/silences", body).await;
        assert_eq!(status, StatusCode::CREATED);
    }

    let mut seen_silences = Vec::new();
    let mut cursor: Option<String> = None;
    let mut first_cursor: Option<String> = None;
    for _ in 0..10 {
        let uri = encode_cursor_path(
            "/v1/silences",
            "limit=2&include_expired=false",
            cursor.as_deref(),
        );
        let (status, body) = request(app.clone(), "GET", &uri, Value::Null).await;
        assert_eq!(status, StatusCode::OK);
        let rows = body["silences"].as_array().unwrap();
        assert!(rows.len() <= 2);
        // Catalog discovery uses limit + 1 lookahead to compute next_cursor.
        assert!(body["examined"].as_u64().unwrap() <= 3);
        for row in rows {
            seen_silences.push(row["id"].as_str().unwrap().to_owned());
        }
        cursor = body["next_cursor"].as_str().map(ToOwned::to_owned);
        if first_cursor.is_none() {
            first_cursor = cursor.clone();
        }
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(seen_silences.len(), 5);

    // Changing include_expired with a cursor bound to include_expired=false must fail with 400.
    let mismatch_uri = encode_cursor_path(
        "/v1/silences",
        "limit=2&include_expired=true",
        first_cursor.as_deref(),
    );
    let (status, _) = request(app.clone(), "GET", &mismatch_uri, Value::Null).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Time intervals bounded pagination.
    for i in 0..5 {
        let body = json!({
            "name": format!("window-{i}"),
            "time_ranges": [{"times": [{"start": "09:00", "end": "17:00"}]}],
            "location": "UTC"
        });
        let (status, _) = request(app.clone(), "POST", "/v1/time-intervals", body).await;
        assert_eq!(status, StatusCode::CREATED);
    }

    let mut seen_intervals = Vec::new();
    let mut interval_cursor: Option<String> = None;
    for _ in 0..10 {
        let uri = encode_cursor_path("/v1/time-intervals", "limit=2", interval_cursor.as_deref());
        let (status, body) = request(app.clone(), "GET", &uri, Value::Null).await;
        assert_eq!(status, StatusCode::OK);
        let rows = body["time_intervals"].as_array().unwrap();
        assert!(rows.len() <= 2);
        // Catalog discovery uses limit + 1 lookahead to compute next_cursor.
        assert!(body["examined"].as_u64().unwrap() <= 3);
        for row in rows {
            seen_intervals.push(row["name"].as_str().unwrap().to_owned());
        }
        interval_cursor = body["next_cursor"].as_str().map(ToOwned::to_owned);
        if interval_cursor.is_none() {
            break;
        }
    }
    assert_eq!(seen_intervals.len(), 5);
}

#[tokio::test]
async fn recurring_skips_claim_keys_enforces_atomic_count_and_prevents_resurrection() {
    let store = Arc::new(MemoryStateStore::new());
    let (app, _) = replica(store.clone());

    // Inject transient worker `:claim` keys under KeyKind::RecurringAction before
    // any definitions exist; they must never count toward admission or break listing.
    for i in 0..3 {
        store
            .set(
                &StateKey::new(
                    "default",
                    "default",
                    KeyKind::RecurringAction,
                    format!("ghost-{i}:claim"),
                ),
                "claimed",
                None,
            )
            .await
            .unwrap();
    }

    let mut created_ids = Vec::new();
    for i in 0..4 {
        let body = json!({
            "cron_expression": "0 * * * *",
            "timezone": "UTC",
            "provider": "webhook",
            "action_type": "notify",
            "payload": {"index": i},
            "description": format!("rec-{i}")
        });
        let (status, resp) = request(app.clone(), "POST", "/v1/recurring", body).await;
        assert_eq!(status, StatusCode::CREATED);
        created_ids.push(resp["id"].as_str().unwrap().to_owned());
    }

    // Bounded pagination over recurring definitions skips `:claim` keys cleanly.
    let mut listed_ids = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..10 {
        let uri = encode_cursor_path("/v1/recurring", "limit=2", cursor.as_deref());
        let (status, body) = request(app.clone(), "GET", &uri, Value::Null).await;
        assert_eq!(status, StatusCode::OK);
        for row in body["recurring_actions"].as_array().unwrap() {
            listed_ids.push(row["id"].as_str().unwrap().to_owned());
        }
        cursor = body["next_cursor"].as_str().map(ToOwned::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(listed_ids.len(), 4);

    // Observe version of first definition, delete it via HTTP, and verify
    // update_recurring_if_present refuses to resurrect the deleted record.
    let first_id = &created_ids[0];
    let def_key = StateKey::new("default", "default", KeyKind::RecurringAction, first_id);
    let (obs_val, obs_ver) = store.get_versioned(&def_key).await.unwrap().unwrap();

    let (status, _) = request(
        app.clone(),
        "DELETE",
        &format!("/v1/recurring/{first_id}"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let resurrected = acteon_state::update_recurring_if_present(
        store.as_ref(),
        &def_key,
        obs_ver,
        &obs_val,
        &obs_val,
    )
    .await
    .unwrap();
    assert!(
        !resurrected,
        "deleted recurring definition must never be resurrected"
    );
    assert!(store.get(&def_key).await.unwrap().is_none());

    // Per-scope counter was decremented atomically from 4 to 3.
    let count_key = acteon_state::recurring_scope_count_key("default", "default");
    let count_val: usize = store
        .get(&count_key)
        .await
        .unwrap()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(count_val, 3);
}

#[tokio::test]
async fn chains_approvals_and_groups_bounded_list_endpoints_validate_limit() {
    let store = Arc::new(MemoryStateStore::new());
    let (app, _) = replica(store);

    for path in ["/v1/chains", "/v1/approvals", "/v1/groups"] {
        let (status, _) =
            request(app.clone(), "GET", &format!("{path}?limit=0"), Value::Null).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "{path} must reject limit=0"
        );

        let (status, _) = request(
            app.clone(),
            "GET",
            &format!("{path}?limit=101"),
            Value::Null,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "{path} must reject limit=101"
        );

        let (status, body): (StatusCode, Value) =
            request(app.clone(), "GET", &format!("{path}?limit=10"), Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{path} must succeed with limit=10");
        assert!(body.is_object());
    }
}
