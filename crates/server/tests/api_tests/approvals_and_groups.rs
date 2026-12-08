use super::*;

#[tokio::test]
async fn dispatch_batch_mixed_rejections_slot_by_index() {
    // Batch of four: index 0 and 2 are correctly signed, index 1 has a
    // bad signature (truncated + re-padded), index 3 is signed by an
    // unknown signer. The response should be the same length as the
    // input, with error entries at 1 and 3 and Executed outcomes at
    // 0 and 2.
    let (state, key) = build_test_state_with_signing(false);
    let metrics = Arc::clone(&state.metrics);
    let app = build_app(state);

    let good_0 = sign_action(test_action(), &key);
    let mut bad_1 = sign_action(test_action(), &key);
    // Flip a byte inside the base64 signature to guarantee a crypto
    // failure without breaking the decoder.
    if let Some(ref mut sig) = bad_1.signature {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(sig.as_bytes())
            .unwrap();
        let mut tampered = bytes.clone();
        tampered[0] ^= 0xFF;
        *sig = base64::engine::general_purpose::STANDARD.encode(tampered);
    }
    let good_2 = sign_action(test_action(), &key);
    let (unknown_key, _) = acteon_crypto::signing::generate_keypair("phantom-signer");
    let bad_3 = sign_action(test_action(), &unknown_key);

    let actions = vec![good_0, bad_1, good_2, bad_3];
    let body = serde_json::to_string(&http_input(&actions)).unwrap();

    let response = app
        .oneshot(
            Request::builder()
                .method(http::Method::POST)
                .uri("/v1/dispatch/batch")
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let arr = json.as_array().unwrap();
    assert_eq!(arr.len(), 4);
    assert!(arr[0].get("Executed").is_some(), "idx 0: {arr:?}");
    assert!(
        arr[1].get("error").is_some(),
        "idx 1 should be an error: {arr:?}"
    );
    assert!(arr[2].get("Executed").is_some(), "idx 2: {arr:?}");
    assert!(
        arr[3].get("error").is_some(),
        "idx 3 should be an error: {arr:?}"
    );
    // The wire messages for InvalidSignature and UnknownSigner must
    // follow the same format so a probing caller can't tell them
    // apart when they target the SAME signer_id. (The signer_id
    // itself is interpolated from caller input and remains visible
    // — the point is that a call targeting `test-signer` can't
    // distinguish "signer exists but wrong key" from "signer
    // doesn't exist at all".)
    assert_eq!(
        arr[1]["error"],
        "signature verification failed for signer 'test-signer'"
    );
    assert_eq!(
        arr[3]["error"],
        "signature verification failed for signer 'phantom-signer'"
    );
    // Metrics should reflect per-branch granularity though.
    let snap = metrics.snapshot();
    assert_eq!(snap.signing_verified, 2);
    assert_eq!(snap.signing_invalid, 1);
    assert_eq!(snap.signing_unknown_signer, 1);
}

#[tokio::test]
async fn dispatch_batch_unsigned_rejected_when_required() {
    let (state, key) = build_test_state_with_signing(true);
    let metrics = Arc::clone(&state.metrics);
    let app = build_app(state);

    // Only the middle action is unsigned; the other two are valid.
    let actions = vec![
        sign_action(test_action(), &key),
        test_action(),
        sign_action(test_action(), &key),
    ];
    let body = serde_json::to_string(&http_input(&actions)).unwrap();

    let response = app
        .oneshot(
            Request::builder()
                .method(http::Method::POST)
                .uri("/v1/dispatch/batch")
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let arr = json.as_array().unwrap();
    assert_eq!(arr.len(), 3);
    assert!(arr[0].get("Executed").is_some());
    assert_eq!(
        arr[1]["error"],
        "unsigned action rejected: signing.reject_unsigned is enabled; \
         provide both 'signature' and 'signer_id' fields"
    );
    assert!(arr[2].get("Executed").is_some());
    let snap = metrics.snapshot();
    assert_eq!(snap.signing_verified, 2);
    assert_eq!(snap.signing_unsigned_rejected, 1);
}

#[tokio::test]
async fn dispatch_batch_all_rejected_skips_dispatch() {
    // When every action fails verification, the gateway dispatch
    // call should be skipped entirely — no rules are evaluated and
    // no gateway dispatch starts. Permits
    // on the dispatch semaphore *are* still taken before signing
    // runs (to bound CPU on Ed25519 verification), but they're
    // released as soon as this handler returns. The response still
    // mirrors the input length with one error per entry.
    let (state, _key) = build_test_state_with_signing(true);
    let app = build_app(state);

    let actions = vec![test_action(), test_action()];
    let body = serde_json::to_string(&http_input(&actions)).unwrap();

    let response = app
        .oneshot(
            Request::builder()
                .method(http::Method::POST)
                .uri("/v1/dispatch/batch")
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let arr = json.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert!(arr[0].get("error").is_some());
    assert!(arr[1].get("error").is_some());
}

#[tokio::test]
async fn list_rules_returns_rule_list() {
    let rules = vec![
        Rule::new("rule-a", Expr::Bool(true), RuleAction::Allow)
            .with_priority(10)
            .with_description("First rule"),
        Rule::new("rule-b", Expr::Bool(false), RuleAction::Deny).with_priority(5),
    ];
    let state = build_test_state(rules);
    let app = build_app(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/v1/rules")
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
    let arr = json.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    // Rules should be sorted by priority: rule-b(5), rule-a(10)
    assert_eq!(arr[0]["name"], "rule-b");
    assert_eq!(arr[1]["name"], "rule-a");
    assert_eq!(arr[1]["description"], "First rule");
}

#[tokio::test]
async fn failed_rule_reload_retains_dispatch_policy() {
    let state = build_test_state(vec![Rule::new(
        "retain-policy",
        Expr::Bool(true),
        RuleAction::Suppress,
    )]);
    let app = build_app(state);
    let directory =
        std::env::temp_dir().join(format!("acteon-reload-http-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&directory).unwrap();
    std::fs::write(directory.join("broken.yaml"), "rules: [").unwrap();

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/rules/reload")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({"directory": directory}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    std::fs::remove_dir_all(&directory).unwrap();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/dispatch")
                .header("content-type", "application/json")
                .body(Body::from(http_input(test_action()).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let outcome: acteon_core::ActionOutcome = serde_json::from_slice(&body).unwrap();
    assert!(
        matches!(outcome, acteon_core::ActionOutcome::Suppressed { rule } if rule == "retain-policy")
    );
}

#[tokio::test]
async fn blocked_provider_does_not_block_rule_update_or_read() {
    struct PausedProvider {
        entered: Arc<tokio::sync::Notify>,
        resume: Arc<tokio::sync::Notify>,
    }
    #[async_trait]
    impl DynProvider for PausedProvider {
        fn name(&self) -> &str {
            "email"
        }
        async fn execute(&self, _: &Action) -> Result<ProviderResponse, ProviderError> {
            self.entered.notify_one();
            self.resume.notified().await;
            Ok(ProviderResponse::success(serde_json::json!({})))
        }
        async fn health_check(&self) -> Result<(), ProviderError> {
            Ok(())
        }
    }
    let entered = Arc::new(tokio::sync::Notify::new());
    let resume = Arc::new(tokio::sync::Notify::new());
    let mut state = build_test_state(vec![]);
    let gateway = GatewayBuilder::new()
        .state(Arc::new(MemoryStateStore::new()))
        .lock(Arc::new(MemoryDistributedLock::new()))
        .rules(vec![Rule::new(
            "policy",
            Expr::Bool(true),
            RuleAction::Allow,
        )])
        .provider(Arc::new(PausedProvider {
            entered: entered.clone(),
            resume: resume.clone(),
        }))
        .build()
        .unwrap();
    state.gateway = Arc::new(gateway);
    let app = build_app(state);
    let dispatch_app = app.clone();
    let dispatch = tokio::spawn(async move {
        dispatch_app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/dispatch")
                    .header("content-type", "application/json")
                    .body(Body::from(http_input(test_action()).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap()
    });
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .unwrap();
    let update = tokio::time::timeout(
        Duration::from_millis(250),
        app.clone().oneshot(
            Request::builder()
                .method("PUT")
                .uri("/v1/rules/policy/enabled")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"enabled":false}"#))
                .unwrap(),
        ),
    )
    .await;
    let directory =
        std::env::temp_dir().join(format!("acteon-concurrent-reload-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&directory).unwrap();
    std::fs::write(directory.join("rules.yaml"), "rules: []").unwrap();
    let reload = tokio::time::timeout(
        Duration::from_millis(250),
        app.clone().oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/rules/reload")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({"directory": directory}).to_string(),
                ))
                .unwrap(),
        ),
    )
    .await;
    std::fs::remove_dir_all(directory).unwrap();
    let read = tokio::time::timeout(
        Duration::from_millis(250),
        app.oneshot(
            Request::builder()
                .uri("/v1/rules")
                .body(Body::empty())
                .unwrap(),
        ),
    )
    .await;
    resume.notify_one();
    assert_eq!(dispatch.await.unwrap().status(), StatusCode::OK);
    assert_eq!(
        reload
            .expect("reload must not wait for a provider")
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        update
            .expect("rule updates must not wait for a provider")
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        read.expect("unrelated reads must not wait for a provider")
            .unwrap()
            .status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn reload_rules_returns_200() {
    let state = build_test_state(vec![]);
    let app = build_app(state);

    // Create a temporary directory with a YAML rule file.
    let tmpdir = std::env::temp_dir().join("acteon-test-rules");
    let _ = std::fs::create_dir_all(&tmpdir);
    let rule_file = tmpdir.join("test.yaml");
    std::fs::write(
        &rule_file,
        r#"
rules:
  - name: test-rule
    priority: 1
    condition:
      field: action.action_type
      eq: "send_email"
    action:
      type: allow
"#,
    )
    .unwrap();

    let body = serde_json::json!({
        "directory": tmpdir.to_str().unwrap()
    });

    let response = app
        .oneshot(
            Request::builder()
                .method(http::Method::POST)
                .uri("/v1/rules/reload")
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_string(&http_input(&body)).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["reloaded"], 1);

    // Clean up.
    let _ = std::fs::remove_dir_all(&tmpdir);
}

#[tokio::test]
async fn set_rule_enabled_toggles() {
    let rules = vec![Rule::new("toggle-me", Expr::Bool(true), RuleAction::Allow)];
    let state = build_test_state(rules);

    // First, disable the rule.
    let app = build_app(state.clone());
    let response = app
        .oneshot(
            Request::builder()
                .method(http::Method::PUT)
                .uri("/v1/rules/toggle-me/enabled")
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"enabled": false}"#))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["enabled"], false);
    assert_eq!(json["name"], "toggle-me");

    // Verify the rule is actually disabled.
    {
        let gw = state.gateway.as_ref();
        assert!(!gw.rules()[0].enabled);
    }

    // Re-enable -- rebuild the router since `oneshot` consumes it.
    let app2 = build_app(state.clone());
    let response = app2
        .oneshot(
            Request::builder()
                .method(http::Method::PUT)
                .uri("/v1/rules/toggle-me/enabled")
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"enabled": true}"#))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["enabled"], true);

    // Verify the rule is enabled again.
    {
        let gw = state.gateway.as_ref();
        assert!(gw.rules()[0].enabled);
    }
}

#[tokio::test]
async fn set_rule_enabled_not_found() {
    let state = build_test_state(vec![]);
    let app = build_app(state);

    let response = app
        .oneshot(
            Request::builder()
                .method(http::Method::PUT)
                .uri("/v1/rules/nonexistent/enabled")
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"enabled": true}"#))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn swagger_ui_returns_200() {
    let state = build_test_state(vec![]);
    let app = build_app(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/swagger-ui/")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains("swagger"), "expected Swagger UI HTML");
}

#[tokio::test]
async fn openapi_json_is_valid() {
    let state = build_test_state(vec![]);
    let app = build_app(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api-doc/openapi.json")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let spec: serde_json::Value = serde_json::from_slice(&body).unwrap();

    // Verify it's an OpenAPI 3.1 document
    assert!(
        spec["openapi"].as_str().unwrap().starts_with("3.1"),
        "expected OpenAPI 3.1.x, got {}",
        spec["openapi"]
    );

    assert!(spec["components"]["schemas"]["DispatchResponse"].is_object());
    for schema in [
        "ProviderExecutionHistory",
        "ProviderHistoryStatus",
        "ProviderHistoryReconciliation",
        "ProviderAttemptStatus",
    ] {
        assert!(
            spec["components"]["schemas"][schema].is_object(),
            "missing history schema {schema}"
        );
    }
    assert!(spec["paths"]["/v1/governance/executions/{execution_id}"]["get"].is_object());
    assert!(spec["components"]["schemas"]["DurableDispatchResponse"].is_object());
    assert!(
        spec["paths"]["/v1/dispatch"]["post"]["parameters"]
            .as_array()
            .unwrap()
            .iter()
            .any(|parameter| parameter["name"] == "durable")
    );

    // Verify all expected paths are present
    let paths = spec["paths"]
        .as_object()
        .expect("paths should be an object");
    assert!(paths.contains_key("/health"), "missing /health");
    assert!(paths.contains_key("/metrics"), "missing /metrics");
    assert!(
        paths.contains_key("/v1/metrics/alerts/prometheus.yaml"),
        "missing Prometheus alert rules"
    );
    assert!(paths.contains_key("/v1/dispatch"), "missing /v1/dispatch");
    assert!(
        paths.contains_key("/v1/dispatch/batch"),
        "missing /v1/dispatch/batch"
    );
    assert!(paths.contains_key("/v1/rules"), "missing /v1/rules");
    assert!(
        paths.contains_key("/v1/rules/reload"),
        "missing /v1/rules/reload"
    );
    assert!(
        paths.contains_key("/v1/rules/{name}/enabled"),
        "missing /v1/rules/{{name}}/enabled"
    );
    // Audit paths
    assert!(paths.contains_key("/v1/audit"), "missing /v1/audit");
    assert!(
        paths.contains_key("/v1/audit/{action_id}"),
        "missing /v1/audit/{{action_id}}"
    );

    // Verify schemas exist
    let schemas = spec["components"]["schemas"]
        .as_object()
        .expect("schemas should be an object");
    assert!(schemas.contains_key("Action"), "missing Action schema");
    assert!(
        schemas.contains_key("ActionOutcome"),
        "missing ActionOutcome schema"
    );
    assert!(
        schemas.contains_key("HealthResponse"),
        "missing HealthResponse schema"
    );
    assert!(
        schemas.contains_key("ErrorResponse"),
        "missing ErrorResponse schema"
    );
    assert!(
        schemas.contains_key("AuditRecord"),
        "missing AuditRecord schema"
    );
    assert!(
        schemas.contains_key("AuditPage"),
        "missing AuditPage schema"
    );
}

// -- Audit-specific tests -------------------------------------------------

#[tokio::test]
async fn audit_disabled_returns_404() {
    let state = build_test_state(vec![]); // no audit
    let app = build_app(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/v1/audit")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn audit_query_returns_records_after_dispatch() {
    let audit: Arc<dyn AuditStore> = Arc::new(MemoryAuditStore::new());
    let state = build_test_state_with_audit(vec![], Some(Arc::clone(&audit)));

    // Dispatch an action.
    let action = test_action();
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

    // Give the async audit task time to complete.
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Query audit records.
    let app2 = build_app(state);
    let response = app2
        .oneshot(
            Request::builder()
                .uri("/v1/audit")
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
    assert!(json["total"].as_u64().unwrap() >= 1);
    let records = json["records"].as_array().unwrap();
    assert!(!records.is_empty());
    assert_eq!(records[0]["verdict"], "allow");
    assert_eq!(records[0]["outcome"], "executed");
}

#[tokio::test]
async fn audit_get_by_action_id() {
    let audit: Arc<dyn AuditStore> = Arc::new(MemoryAuditStore::new());
    let state = build_test_state_with_audit(vec![], Some(Arc::clone(&audit)));

    let action = test_action();
    let action_id = action.id.to_string();
    let action_body = serde_json::to_string(&http_input(&action)).unwrap();

    // Dispatch the action.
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

    // Give the async audit task time to complete.
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Look up by action ID.
    let app2 = build_app(state);
    let response = app2
        .oneshot(
            Request::builder()
                .uri(format!("/v1/audit/{action_id}"))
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
    assert_eq!(json["action_id"], action_id);
    assert_eq!(json["namespace"], "default");
    assert_eq!(json["provider"], "email");
}

#[tokio::test]
async fn test_dispatch_concurrency_limit_enforced() {
    let mut state = build_test_state(vec![]);
    // Set semaphore to 0 to simulate full capacity
    state.dispatch_semaphore = Arc::new(tokio::sync::Semaphore::new(0));

    let app = build_app(state);

    let action = test_action();
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/dispatch")
                .header("X-Acteon-Role", "admin")
                .header("Content-Type", "application/json")
                .body(Body::from(
                    serde_json::to_vec(&http_input(&action)).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    let body_bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
    assert_eq!(body["error"], "rate limit exceeded");
}

#[tokio::test]
async fn test_dispatch_batch_concurrency_limit_enforced() {
    let mut state = build_test_state(vec![]);
    // Set semaphore to 1, but we'll try to dispatch 2 actions in a batch
    state.dispatch_semaphore = Arc::new(tokio::sync::Semaphore::new(1));

    let app = build_app(state);

    let actions = vec![test_action(), test_action()];
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/dispatch/batch")
                .header("X-Acteon-Role", "admin")
                .header("Content-Type", "application/json")
                .body(Body::from(
                    serde_json::to_vec(&http_input(&actions)).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn audit_get_nonexistent_returns_404() {
    let audit: Arc<dyn AuditStore> = Arc::new(MemoryAuditStore::new());
    let state = build_test_state_with_audit(vec![], Some(audit));

    let app = build_app(state);
    let response = app
        .oneshot(
            Request::builder()
                .uri("/v1/audit/nonexistent-action-id")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn audit_query_filters_work() {
    let audit: Arc<dyn AuditStore> = Arc::new(MemoryAuditStore::new());
    let state = build_test_state_with_audit(vec![], Some(Arc::clone(&audit)));

    // Dispatch an action.
    let action = test_action();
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

    tokio::time::sleep(Duration::from_millis(100)).await;

    // Query with matching filter.
    let app2 = build_app(state.clone());
    let response = app2
        .oneshot(
            Request::builder()
                .uri("/v1/audit")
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
    assert!(json["total"].as_u64().unwrap() >= 1);

    // Query with non-matching filter.
    let app3 = build_app(state);
    let response = app3
        .oneshot(
            Request::builder()
                .uri("/v1/audit?provider=unknown-provider")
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
    assert_eq!(json["total"].as_u64().unwrap(), 0);
}

#[tokio::test]
async fn dispatch_without_audit_still_works() {
    let state = build_test_state(vec![]); // no audit
    let app = build_app(state);

    let action = test_action();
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

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(json.get("Executed").is_some());
}

// -- Approval REST API tests --------------------------------------------------

#[tokio::test]
async fn approval_dispatch_returns_pending_with_signed_urls() {
    let state = build_approval_state(vec![approval_rule(3600)]);
    let (approval_id, approve_url, reject_url) = dispatch_refund_and_get_pending(&state).await;

    assert!(!approval_id.is_empty());
    assert!(
        approve_url.starts_with("https://test.example.com/v1/approvals/"),
        "approve_url should start with external_url prefix, got {approve_url}"
    );
    assert!(
        reject_url.starts_with("https://test.example.com/v1/approvals/"),
        "reject_url should start with external_url prefix, got {reject_url}"
    );
    assert!(parse_query_param(&approve_url, "sig").is_some());
    assert!(parse_query_param(&approve_url, "expires_at").is_some());
    assert!(parse_query_param(&reject_url, "sig").is_some());
    assert!(parse_query_param(&reject_url, "expires_at").is_some());
    assert!(
        parse_query_param(&approve_url, "kid").is_some(),
        "approve_url should contain kid parameter"
    );
    assert!(
        parse_query_param(&reject_url, "kid").is_some(),
        "reject_url should contain kid parameter"
    );
}

#[tokio::test]
async fn approval_approve_via_rest_executes_action() {
    let state = build_approval_state(vec![approval_rule(3600)]);
    let (approval_id, approve_url, _) = dispatch_refund_and_get_pending(&state).await;

    let sig = parse_query_param(&approve_url, "sig").unwrap();
    let expires_at = parse_query_param(&approve_url, "expires_at").unwrap();
    let kid = parse_query_param(&approve_url, "kid").unwrap();

    // POST /v1/approvals/{ns}/{tenant}/{id}/approve?sig=...&expires_at=...&kid=...
    let app = build_app(state.clone());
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

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["status"], "approved");
    assert!(
        json["outcome"].is_object(),
        "approved action should have execution outcome"
    );

    // Verify status via GET
    let app2 = build_app(state);
    let response = app2
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/v1/approvals/{approval_id}?sig={sig}&expires_at={expires_at}&kid={kid}"
                ))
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
    assert_eq!(json["status"], "approved");
}

#[tokio::test]
async fn approval_reject_via_rest_updates_status() {
    let state = build_approval_state(vec![approval_rule(3600)]);
    let (approval_id, _, reject_url) = dispatch_refund_and_get_pending(&state).await;

    let sig = parse_query_param(&reject_url, "sig").unwrap();
    let expires_at = parse_query_param(&reject_url, "expires_at").unwrap();
    let kid = parse_query_param(&reject_url, "kid").unwrap();

    // POST /v1/approvals/{ns}/{tenant}/{id}/reject?sig=...&expires_at=...&kid=...
    let app = build_app(state.clone());
    let response = app
        .oneshot(
            Request::builder()
                .method(http::Method::POST)
                .uri(format!(
                    "/v1/approvals/{approval_id}/reject?sig={sig}&expires_at={expires_at}&kid={kid}"
                ))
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
    assert_eq!(json["status"], "rejected");
    assert!(
        json["outcome"].is_null(),
        "rejected action should have no execution outcome"
    );

    // Verify status via GET
    let app2 = build_app(state);
    let response = app2
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/v1/approvals/{approval_id}?sig={sig}&expires_at={expires_at}&kid={kid}"
                ))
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
    assert_eq!(json["status"], "rejected");
}

#[tokio::test]
async fn approval_notification_failure_still_creates_pending() {
    let state = build_approval_state_with_providers(
        vec![approval_rule(3600)],
        vec![
            Arc::new(MockProvider::new("payments")) as Arc<dyn DynProvider>,
            Arc::new(FailingMockProvider::new("slack")),
        ],
    );

    let app = build_app(state);
    let action = refund_action();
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

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let pending = json
        .get("PendingApproval")
        .expect("should still return PendingApproval even with notification failure");

    assert_eq!(
        pending["notification_sent"], false,
        "notification_sent should be false when slack provider fails"
    );
    assert!(
        !pending["approval_id"].as_str().unwrap().is_empty(),
        "approval_id should still be present"
    );
}
