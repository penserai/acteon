use super::*;

#[tokio::test]
async fn approval_expired_link_returns_404() {
    let state = build_approval_state(vec![approval_rule(2)]);
    let (approval_id, approve_url, _) = dispatch_refund_and_get_pending(&state).await;

    let sig = parse_query_param(&approve_url, "sig").unwrap();
    let expires_at = parse_query_param(&approve_url, "expires_at").unwrap();
    let kid = parse_query_param(&approve_url, "kid").unwrap();

    // Wait for the approval to expire (2-second timeout + buffer).
    tokio::time::sleep(Duration::from_secs(3)).await;

    let app = build_app(state);
    let response = app
        .oneshot(
            Request::builder()
                .method(http::Method::POST)
                .uri(format!(
                    "/v1/approvals/{approval_id}/approve?sig={sig}&expires_at={expires_at}&kid={kid}"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(
        response.status(),
        StatusCode::NOT_FOUND,
        "expired approval should return 404"
    );
}

// -- Replay tests -----------------------------------------------------------

#[tokio::test]
async fn replay_single_action_works() {
    let audit: Arc<dyn AuditStore> = Arc::new(MemoryAuditStore::new());
    let state = build_test_state_with_audit(vec![], Some(Arc::clone(&audit)));

    // 1. Dispatch original action
    let action = test_action();
    let original_id = action.id.to_string();
    let action_body = serde_json::to_string(&http_input(&action)).unwrap();

    let app = build_app(state.clone());
    let response = app
        .oneshot(
            Request::builder()
                .method(http::Method::POST)
                .uri("/v1/dispatch")
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(action_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    // Wait for audit
    tokio::time::sleep(Duration::from_millis(100)).await;

    // 2. Replay the action
    let app2 = build_app(state.clone());
    let response = app2
        .oneshot(
            Request::builder()
                .method(http::Method::POST)
                .uri(format!("/v1/audit/{original_id}/replay"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let result: serde_json::Value = serde_json::from_slice(&body).unwrap();

    assert_eq!(result["original_action_id"], original_id);
    assert!(result["success"].as_bool().unwrap());
    let new_id = result["new_action_id"].as_str().unwrap().to_string();
    assert_ne!(new_id, original_id);

    // Wait for replay audit
    tokio::time::sleep(Duration::from_millis(100)).await;

    // 3. Verify replayed action in audit
    let app3 = build_app(state);
    let response = app3
        .oneshot(
            Request::builder()
                .uri(format!("/v1/audit/{new_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();

    assert_eq!(json["action_id"], new_id);
    // Check metadata
    let metadata = json["metadata"].as_object().unwrap();
    assert_eq!(metadata["replayed_from"].as_str().unwrap(), original_id);
}

#[tokio::test]
async fn replay_bulk_actions_works() {
    let audit: Arc<dyn AuditStore> = Arc::new(MemoryAuditStore::new());
    let state = build_test_state_with_audit(vec![], Some(Arc::clone(&audit)));

    // 1. Dispatch multiple actions
    for i in 0..3 {
        let mut action = test_action();
        action
            .metadata
            .labels
            .insert("batch_id".into(), "test-batch".into());
        // Modify payload slightly to differentiate if needed, though not strictly required
        action.payload = serde_json::json!({"i": i});

        let action_body = serde_json::to_string(&http_input(&action)).unwrap();
        let app = build_app(state.clone());
        let _ = app
            .oneshot(
                Request::builder()
                    .method(http::Method::POST)
                    .uri("/v1/dispatch")
                    .header(http::header::CONTENT_TYPE, "application/json")
                    .body(Body::from(action_body))
                    .unwrap(),
            )
            .await
            .unwrap();
    }

    // Wait for audit
    tokio::time::sleep(Duration::from_millis(100)).await;

    // 2. Bulk replay
    let app2 = build_app(state.clone());
    let response = app2
        .oneshot(
            Request::builder()
                .method(http::Method::POST)
                .uri("/v1/audit/replay?limit=10")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let summary: serde_json::Value = serde_json::from_slice(&body).unwrap();

    assert_eq!(summary["replayed"].as_u64().unwrap(), 3);
    assert_eq!(summary["failed"].as_u64().unwrap(), 0);
    assert_eq!(summary["skipped"].as_u64().unwrap(), 0);
    assert_eq!(summary["results"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn recurring_create_returns_201() {
    let state = build_test_state(vec![]);
    let app = build_app(state);

    let body = create_recurring_body("0 9 * * MON-FRI");
    let response = app
        .oneshot(
            Request::builder()
                .method(http::Method::POST)
                .uri("/v1/recurring")
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_string(&http_input(&body)).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::CREATED);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();

    assert!(json["id"].is_string());
    assert!(!json["id"].as_str().unwrap().is_empty());
    assert_eq!(json["status"], "active");
    assert!(json["next_execution_at"].is_string());
}

#[tokio::test]
async fn recurring_create_invalid_cron_returns_400() {
    let state = build_test_state(vec![]);
    let app = build_app(state);

    let body = serde_json::json!({
        "namespace": "ns",
        "tenant": "t",
        "provider": "email",
        "action_type": "send",
        "payload": {},
        "cron_expression": "not-a-cron"
    });

    let response = app
        .oneshot(
            Request::builder()
                .method(http::Method::POST)
                .uri("/v1/recurring")
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_string(&http_input(&body)).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn recurring_create_invalid_timezone_returns_400() {
    let state = build_test_state(vec![]);
    let app = build_app(state);

    let body = serde_json::json!({
        "namespace": "ns",
        "tenant": "t",
        "provider": "email",
        "action_type": "send",
        "payload": {},
        "cron_expression": "0 9 * * MON-FRI",
        "timezone": "Mars/Olympus"
    });

    let response = app
        .oneshot(
            Request::builder()
                .method(http::Method::POST)
                .uri("/v1/recurring")
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_string(&http_input(&body)).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn recurring_create_too_frequent_cron_returns_400() {
    let state = build_test_state(vec![]);
    let app = build_app(state);

    // Every 30 seconds (6-field cron with seconds) — violates the 60s minimum interval.
    let body = serde_json::json!({
        "namespace": "ns",
        "tenant": "t",
        "provider": "email",
        "action_type": "send",
        "payload": {},
        "cron_expression": "*/30 * * * * *"
    });

    let response = app
        .oneshot(
            Request::builder()
                .method(http::Method::POST)
                .uri("/v1/recurring")
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_string(&http_input(&body)).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn recurring_get_not_found_returns_404() {
    let state = build_test_state(vec![]);
    let app = build_app(state);

    let response = app
        .oneshot(
            Request::builder()
                .method(http::Method::GET)
                .uri("/v1/recurring/nonexistent-id")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn recurring_create_then_get_roundtrip() {
    let state = build_test_state(vec![]);

    // Create.
    let app = build_app(state.clone());
    let body = serde_json::json!({
        "namespace": "notifications",
        "tenant": "tenant-1",
        "provider": "email",
        "action_type": "send_digest",
        "payload": {"to": "team@example.com"},
        "cron_expression": "0 9 * * MON-FRI",
        "timezone": "US/Eastern",
        "description": "Morning digest"
    });

    let response = app
        .oneshot(
            Request::builder()
                .method(http::Method::POST)
                .uri("/v1/recurring")
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_string(&http_input(&body)).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::CREATED);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let create_json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let id = create_json["id"].as_str().unwrap();

    // Get.
    let app2 = build_app(state.clone());
    let response = app2
        .oneshot(
            Request::builder()
                .method(http::Method::GET)
                .uri(&format!("/v1/recurring/{id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let detail: serde_json::Value = serde_json::from_slice(&bytes).unwrap();

    assert_eq!(detail["id"], id);
    assert_eq!(detail["cron_expr"], "0 9 * * MON-FRI");
    assert_eq!(detail["timezone"], "US/Eastern");
    assert_eq!(detail["enabled"], true);
    assert_eq!(detail["provider"], "email");
    assert_eq!(detail["action_type"], "send_digest");
    assert_eq!(detail["description"], "Morning digest");
    assert!(detail["next_execution_at"].is_string());
}

#[tokio::test]
async fn recurring_list_returns_200() {
    let state = build_test_state(vec![]);

    // Create two recurring actions.
    for cron in &["0 9 * * MON-FRI", "0 18 * * *"] {
        let app = build_app(state.clone());
        let body = create_recurring_body(cron);
        let response = app
            .oneshot(
                Request::builder()
                    .method(http::Method::POST)
                    .uri("/v1/recurring")
                    .header(http::header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::to_string(&http_input(&body)).unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
    }

    // List.
    let app = build_app(state.clone());
    let response = app
        .oneshot(
            Request::builder()
                .method(http::Method::GET)
                .uri("/v1/recurring")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let list: serde_json::Value = serde_json::from_slice(&bytes).unwrap();

    assert_eq!(list["count"].as_u64().unwrap(), 2);
    assert_eq!(list["recurring_actions"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn recurring_delete_returns_204() {
    let state = build_test_state(vec![]);

    // Create.
    let app = build_app(state.clone());
    let body = create_recurring_body("0 9 * * MON-FRI");
    let response = app
        .oneshot(
            Request::builder()
                .method(http::Method::POST)
                .uri("/v1/recurring")
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_string(&http_input(&body)).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let create_json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let id = create_json["id"].as_str().unwrap();

    // Delete.
    let app2 = build_app(state.clone());
    let response = app2
        .oneshot(
            Request::builder()
                .method(http::Method::DELETE)
                .uri(&format!("/v1/recurring/{id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    // Verify it's gone.
    let app3 = build_app(state.clone());
    let response = app3
        .oneshot(
            Request::builder()
                .method(http::Method::GET)
                .uri(&format!("/v1/recurring/{id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn recurring_delete_not_found_returns_404() {
    let state = build_test_state(vec![]);
    let app = build_app(state);

    let response = app
        .oneshot(
            Request::builder()
                .method(http::Method::DELETE)
                .uri("/v1/recurring/nonexistent-id")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn recurring_pause_and_resume_lifecycle() {
    let state = build_test_state(vec![]);

    // Create.
    let app = build_app(state.clone());
    let body = create_recurring_body("0 9 * * MON-FRI");
    let response = app
        .oneshot(
            Request::builder()
                .method(http::Method::POST)
                .uri("/v1/recurring")
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_string(&http_input(&body)).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let create_json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let id = create_json["id"].as_str().unwrap();

    // Pause.
    let app2 = build_app(state.clone());
    let pause_body = serde_json::json!({
        "namespace": "notifications",
        "tenant": "tenant-1"
    });
    let response = app2
        .oneshot(
            Request::builder()
                .method(http::Method::POST)
                .uri(&format!("/v1/recurring/{id}/pause"))
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_string(&http_input(&pause_body)).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let paused: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(paused["enabled"], false);
    assert!(paused["next_execution_at"].is_null());

    // Pause again should return 409 (already paused).
    let app3 = build_app(state.clone());
    let response = app3
        .oneshot(
            Request::builder()
                .method(http::Method::POST)
                .uri(&format!("/v1/recurring/{id}/pause"))
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_string(&http_input(&pause_body)).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::CONFLICT);

    // Resume.
    let app4 = build_app(state.clone());
    let response = app4
        .oneshot(
            Request::builder()
                .method(http::Method::POST)
                .uri(&format!("/v1/recurring/{id}/resume"))
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_string(&http_input(&pause_body)).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let resumed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(resumed["enabled"], true);
    assert!(resumed["next_execution_at"].is_string());

    // Resume again should return 409 (already active).
    let app5 = build_app(state.clone());
    let response = app5
        .oneshot(
            Request::builder()
                .method(http::Method::POST)
                .uri(&format!("/v1/recurring/{id}/resume"))
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_string(&http_input(&pause_body)).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::CONFLICT);
}

#[tokio::test]
async fn recurring_update_changes_cron() {
    let state = build_test_state(vec![]);

    // Create.
    let app = build_app(state.clone());
    let body = create_recurring_body("0 9 * * MON-FRI");
    let response = app
        .oneshot(
            Request::builder()
                .method(http::Method::POST)
                .uri("/v1/recurring")
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_string(&http_input(&body)).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let create_json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let id = create_json["id"].as_str().unwrap();

    // Update cron expression.
    let app2 = build_app(state.clone());
    let update_body = serde_json::json!({
        "namespace": "notifications",
        "tenant": "tenant-1",
        "cron_expression": "0 18 * * *"
    });
    let response = app2
        .oneshot(
            Request::builder()
                .method(http::Method::PUT)
                .uri(&format!("/v1/recurring/{id}"))
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_string(&http_input(&update_body)).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let updated: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(updated["cron_expr"], "0 18 * * *");
    assert!(updated["next_execution_at"].is_string());
}

#[tokio::test]
async fn recurring_update_invalid_cron_returns_400() {
    let state = build_test_state(vec![]);

    // Create.
    let app = build_app(state.clone());
    let body = create_recurring_body("0 9 * * MON-FRI");
    let response = app
        .oneshot(
            Request::builder()
                .method(http::Method::POST)
                .uri("/v1/recurring")
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_string(&http_input(&body)).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let create_json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let id = create_json["id"].as_str().unwrap();

    // Update with invalid cron.
    let app2 = build_app(state.clone());
    let update_body = serde_json::json!({
        "namespace": "notifications",
        "tenant": "tenant-1",
        "cron_expression": "invalid-cron"
    });
    let response = app2
        .oneshot(
            Request::builder()
                .method(http::Method::PUT)
                .uri(&format!("/v1/recurring/{id}"))
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_string(&http_input(&update_body)).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn recurring_list_with_status_filter() {
    let state = build_test_state(vec![]);

    // Create an active recurring action.
    let app = build_app(state.clone());
    let body = create_recurring_body("0 9 * * MON-FRI");
    let response = app
        .oneshot(
            Request::builder()
                .method(http::Method::POST)
                .uri("/v1/recurring")
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_string(&http_input(&body)).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let create_json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let id = create_json["id"].as_str().unwrap();

    // Pause it.
    let app2 = build_app(state.clone());
    let pause_body = serde_json::json!({
        "namespace": "notifications",
        "tenant": "tenant-1"
    });
    let response = app2
        .oneshot(
            Request::builder()
                .method(http::Method::POST)
                .uri(&format!("/v1/recurring/{id}/pause"))
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_string(&http_input(&pause_body)).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    // List with status=active should return 0.
    let app3 = build_app(state.clone());
    let response = app3
        .oneshot(
            Request::builder()
                .method(http::Method::GET)
                .uri("/v1/recurring?status=active")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let list: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(list["count"].as_u64().unwrap(), 0);

    // List with status=paused should return 1.
    let app4 = build_app(state.clone());
    let response = app4
        .oneshot(
            Request::builder()
                .method(http::Method::GET)
                .uri("/v1/recurring?status=paused")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let list: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(list["count"].as_u64().unwrap(), 1);
}

// =========================================================================
// Rule coverage endpoint
// =========================================================================

#[tokio::test]
async fn rule_coverage_returns_404_without_analytics() {
    // No analytics wired up.
    let state = build_test_state(vec![]);
    let app = build_app(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/v1/rules/coverage")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn rule_coverage_aggregates_dispatched_actions() {
    let audit: Arc<dyn AuditStore> = Arc::new(MemoryAuditStore::new());
    let state = build_test_state_with_audit_and_analytics(vec![], Some(Arc::clone(&audit)), true);

    // Dispatch three actions through the gateway so the audit store receives
    // real records.
    let app = build_app(state.clone());
    for _ in 0..3 {
        let action_body = serde_json::to_string(&http_input(&test_action())).unwrap();
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(http::Method::POST)
                    .uri("/v1/dispatch")
                    .header(http::header::CONTENT_TYPE, "application/json")
                    .body(Body::from(action_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    // Give async audit writes time to land.
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Query coverage.
    let response = build_app(state)
        .oneshot(
            Request::builder()
                .uri("/v1/rules/coverage")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();

    // Shape checks: fields from the new server-side report.
    assert!(json["scanned_from"].is_string());
    assert!(json["scanned_to"].is_string());
    assert_eq!(json["total_actions"].as_u64().unwrap(), 3);
    assert_eq!(json["unique_combinations"].as_u64().unwrap(), 1);
    // No rules were loaded, so all three actions are uncovered.
    assert_eq!(json["uncovered"].as_u64().unwrap(), 1);
    assert_eq!(json["fully_covered"].as_u64().unwrap(), 0);
    assert_eq!(json["rules_loaded"].as_u64().unwrap(), 0);

    let entries = json["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    let entry = &entries[0];
    assert_eq!(entry["namespace"], "default");
    assert_eq!(entry["tenant"], "default");
    assert_eq!(entry["provider"], "email");
    assert_eq!(entry["action_type"], "send_email");
    assert_eq!(entry["total"].as_u64().unwrap(), 3);
    assert_eq!(entry["covered"].as_u64().unwrap(), 0);
    assert_eq!(entry["uncovered"].as_u64().unwrap(), 3);

    // No rules loaded -> no unmatched rules.
    assert!(json["unmatched_rules"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn scoped_api_key_allows_in_scope_dispatch() {
    let state = build_test_state_with_auth(vec![default_test_grant()]);
    let app = build_app(state);
    let action = action_for("notifications", "tenant-1", "email", "send_email");
    assert_eq!(dispatch_with_key(app, &action).await, StatusCode::OK);
}

#[tokio::test]
async fn scoped_api_key_denies_wrong_tenant() {
    let state = build_test_state_with_auth(vec![default_test_grant()]);
    let app = build_app(state);
    let action = action_for("notifications", "tenant-2", "email", "send_email");
    assert_eq!(
        dispatch_with_forged_scope(app, &action).await,
        StatusCode::UNPROCESSABLE_ENTITY
    );
}

#[tokio::test]
async fn scoped_api_key_denies_wrong_namespace() {
    let state = build_test_state_with_auth(vec![default_test_grant()]);
    let app = build_app(state);
    let action = action_for("alerts", "tenant-1", "email", "send_email");
    assert_eq!(
        dispatch_with_forged_scope(app, &action).await,
        StatusCode::UNPROCESSABLE_ENTITY
    );
}

#[tokio::test]
async fn scoped_api_key_denies_wrong_provider() {
    // Provider scoping is the new dimension — verify it actually fires.
    let state = build_test_state_with_auth(vec![default_test_grant()]);
    let app = build_app(state);
    let action = action_for("notifications", "tenant-1", "sms", "send_email");
    assert_eq!(dispatch_with_key(app, &action).await, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn scoped_api_key_denies_wrong_action_type() {
    let state = build_test_state_with_auth(vec![default_test_grant()]);
    let app = build_app(state);
    let action = action_for("notifications", "tenant-1", "email", "draft_email");
    assert_eq!(dispatch_with_key(app, &action).await, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn scoped_api_key_rejects_request_scope_even_for_hierarchical_grants() {
    // Grant on parent tenant "tenant-1" should cover child "tenant-1.us-east".
    let state = build_test_state_with_auth(vec![default_test_grant()]);
    let app = build_app(state);
    let action = action_for("notifications", "tenant-1.us-east", "email", "send_email");
    assert_eq!(
        dispatch_with_forged_scope(app, &action).await,
        StatusCode::UNPROCESSABLE_ENTITY
    );
}

#[tokio::test]
async fn scoped_api_key_hierarchical_matching_is_one_way() {
    // Grant on child "tenant-1.us-east" should NOT cover parent "tenant-1".
    let mut grant = default_test_grant();
    grant.tenants = vec!["tenant-1.us-east".to_string()];
    let state = build_test_state_with_auth(vec![grant]);
    let app = build_app(state);
    let action = action_for("notifications", "tenant-1", "email", "send_email");
    assert_eq!(
        dispatch_with_forged_scope(app, &action).await,
        StatusCode::UNPROCESSABLE_ENTITY
    );
}

#[tokio::test]
async fn scoped_api_key_hierarchical_does_not_match_prefix_without_dot() {
    // Grant on "tenant-1" should NOT match "tenant-1-corp" (no dot separator).
    let state = build_test_state_with_auth(vec![default_test_grant()]);
    let app = build_app(state);
    let action = action_for("notifications", "tenant-1-corp", "email", "send_email");
    assert_eq!(
        dispatch_with_forged_scope(app, &action).await,
        StatusCode::UNPROCESSABLE_ENTITY
    );
}

#[tokio::test]
async fn api_key_via_bearer_header_authenticates() {
    // Regression: SDKs send API keys via `Authorization: Bearer`, not
    // `x-api-key`. Previously the middleware tried JWT validation first,
    // failed, and returned 401. It should fall back to API-key lookup.
    let state = build_test_state_with_auth(vec![default_test_grant()]);
    let app = build_app(state);
    let action = action_for("notifications", "tenant-1", "email", "send_email");
    let body = serde_json::to_string(&http_input(&action)).unwrap();

    let response = app
        .oneshot(
            Request::builder()
                .method(http::Method::POST)
                .uri("/v1/dispatch")
                .header(http::header::CONTENT_TYPE, "application/json")
                .header(http::header::AUTHORIZATION, "Bearer test-raw-key")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn api_key_via_x_api_key_header_still_works() {
    // The legacy `X-API-Key` header path must remain supported for curl
    // examples and non-SDK tooling.
    let state = build_test_state_with_auth(vec![default_test_grant()]);
    let app = build_app(state);
    let action = action_for("notifications", "tenant-1", "email", "send_email");
    let body = serde_json::to_string(&http_input(&action)).unwrap();

    let response = app
        .oneshot(
            Request::builder()
                .method(http::Method::POST)
                .uri("/v1/dispatch")
                .header(http::header::CONTENT_TYPE, "application/json")
                .header("x-api-key", "test-raw-key")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn missing_credentials_returns_401() {
    let state = build_test_state_with_auth(vec![default_test_grant()]);
    let app = build_app(state);
    let action = action_for("notifications", "tenant-1", "email", "send_email");
    let body = serde_json::to_string(&http_input(&action)).unwrap();

    let response = app
        .oneshot(
            Request::builder()
                .method(http::Method::POST)
                .uri("/v1/dispatch")
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn invalid_api_key_returns_401() {
    let state = build_test_state_with_auth(vec![default_test_grant()]);
    let app = build_app(state);
    let action = action_for("notifications", "tenant-1", "email", "send_email");
    let body = serde_json::to_string(&http_input(&action)).unwrap();

    let response = app
        .oneshot(
            Request::builder()
                .method(http::Method::POST)
                .uri("/v1/dispatch")
                .header(http::header::CONTENT_TYPE, "application/json")
                .header(http::header::AUTHORIZATION, "Bearer not-a-real-key")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}
