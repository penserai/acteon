use super::*;

#[tokio::test]
async fn tenant_authz_chains_get_denies_cross_tenant() {
    let app = build_app(build_test_state_with_auth(vec![default_test_grant()]));
    let status = auth_get_status(
        app,
        "/v1/chains/some-id?namespace=notifications&tenant=tenant-2",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn tenant_authz_recurring_list_denies_cross_tenant() {
    let app = build_app(build_test_state_with_auth(vec![default_test_grant()]));
    let status =
        auth_get_status(app, "/v1/recurring?namespace=notifications&tenant=tenant-2").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn tenant_authz_events_list_denies_cross_tenant() {
    let app = build_app(build_test_state_with_auth(vec![default_test_grant()]));
    let status = auth_get_status(app, "/v1/events?namespace=notifications&tenant=tenant-2").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn tenant_authz_quota_create_denies_cross_tenant() {
    let app = build_app(build_test_state_with_auth(vec![default_test_grant()]));
    let body = serde_json::json!({
        "namespace": "notifications",
        "tenant": "tenant-2",
        "max_actions": 1000,
        "window": "daily",
        "overage_behavior": "block",
    });
    let status = auth_post_status(app, "/v1/quotas", body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn tenant_authz_quota_wildcard_cannot_supply_scope() {
    let app = build_app(build_test_state_with_auth(vec![wildcard_admin_grant()]));
    let body = serde_json::json!({
        "namespace": "notifications",
        "tenant": "tenant-2",
        "max_actions": 1000,
        "window": "daily",
        "overage_behavior": "block",
    });
    let status = auth_post_status(app, "/v1/quotas", body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn tenant_authz_retention_create_denies_cross_tenant() {
    let app = build_app(build_test_state_with_auth(vec![default_test_grant()]));
    let body = serde_json::json!({ "namespace": "notifications", "tenant": "tenant-2" });
    let status = auth_post_status(app, "/v1/retention", body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn tenant_authz_dlq_stats_allows_scoped_caller() {
    let app = build_app(build_test_state_with_auth(vec![default_test_grant()]));
    let status = auth_get_status(app, "/v1/dlq/stats").await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn tenant_authz_dlq_stats_allows_wildcard() {
    let app = build_app(build_test_state_with_auth(vec![wildcard_admin_grant()]));
    let status = auth_get_status(app, "/v1/dlq/stats").await;
    assert_ne!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn tenant_authz_dlq_stats_allows_namespace_scoped_wildcard_tenant() {
    let grant = Grant {
        tenants: vec!["*".to_string()],
        namespaces: vec!["notifications".to_string()],
        providers: vec!["*".to_string()],
        actions: vec!["*".to_string()],
        agent_id: None,
    };
    let app = build_app(build_test_state_with_auth(vec![grant]));
    let status = auth_get_status(app, "/v1/dlq/stats").await;
    assert_eq!(status, StatusCode::OK);
}

// Durable admission must retain the transport's signature, grant, and replay gates.
#[tokio::test]
async fn durable_dispatch_replays_receipt_without_bypassing_action_id_replay_protection() {
    let mut state = build_test_state(vec![]);
    state.replay_protection = Some((true, 3600));
    let app = build_app(state);
    let action = test_action().with_dedup_key("durable-incident");
    let request = |action: &Action, path: &str| {
        Request::builder()
            .method("POST")
            .uri(path)
            .header(http::header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&http_input(action)).unwrap()))
            .unwrap()
    };
    let first = app
        .clone()
        .oneshot(request(&action, "/v1/dispatch?durable=true"))
        .await
        .unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    let first: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(first.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(first["replayed"], false);
    assert_eq!(first["receipt"]["status"]["state"], "completed");
    let replay = app
        .clone()
        .oneshot(request(&action, "/v1/dispatch?durable=true"))
        .await
        .unwrap();
    assert_eq!(replay.status(), StatusCode::OK);
    let replay: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(replay.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(replay["replayed"], true);
    assert_eq!(first["receipt"], replay["receipt"]);
    let mut changed = action.clone();
    changed.payload = serde_json::json!({"to":"different@example.com"});
    assert_eq!(
        app.clone()
            .oneshot(request(&changed, "/v1/dispatch?durable=true"))
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    let mut other_key = action.clone();
    other_key.dedup_key = Some("another-key".into());
    assert_eq!(
        app.clone()
            .oneshot(request(&other_key, "/v1/dispatch?durable=true"))
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        app.oneshot(request(&action, "/v1/dispatch"))
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn durable_dispatch_verifies_every_retry_signature() {
    let (state, key) = build_test_state_with_signing(true);
    let app = build_app(state);
    let action = sign_action(test_action().with_dedup_key("signed-incident"), &key);
    let request = |action: &Action| {
        Request::builder()
            .method("POST")
            .uri("/v1/dispatch?durable=true")
            .header(http::header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&http_input(action)).unwrap()))
            .unwrap()
    };
    assert_eq!(
        app.clone()
            .oneshot(request(&action))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let mut forged = action.clone();
    forged.signature = Some("forged".into());
    assert_eq!(
        app.clone()
            .oneshot(request(&forged))
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        app.oneshot(request(&action)).await.unwrap().status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn durable_dispatch_requires_grants_explicit_key_and_execution_mode() {
    let state = build_test_state_with_auth(vec![default_test_grant()]);
    let app = build_app(state);
    let request = |action: &Action, path: &str| {
        Request::builder()
            .method("POST")
            .uri(path)
            .header(http::header::CONTENT_TYPE, "application/json")
            .header(auth_headers().0, auth_headers().1)
            .body(Body::from(serde_json::to_vec(&http_input(action)).unwrap()))
            .unwrap()
    };
    assert_eq!(
        app.clone()
            .oneshot(request(&test_action(), "/v1/dispatch?durable=true"))
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    let action = test_action().with_dedup_key("authorized-incident");
    assert_eq!(
        app.clone()
            .oneshot(request(&action, "/v1/dispatch?durable=true&dry_run=true"))
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );

    assert_eq!(
        app.clone()
            .oneshot(request(
                &action,
                "/v1/dispatch?durable=true&tenant=other-tenant"
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );

    assert_eq!(
        app.oneshot(request(&action, "/v1/dispatch?durable=true"))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
}

// The checked inventory is exercised through the production router, not just
// the permission evaluator. Invalid JSON proves rejection precedes extraction.
#[tokio::test]
async fn canonical_public_get_routes_preserve_head_behavior() {
    let app = build_app(build_test_state(vec![]));
    for route in acteon_server::api::routes::ROUTES
        .iter()
        .filter(|route| route.public && route.method == "GET")
    {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("HEAD")
                    .uri(route.path)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_ne!(response.status(), StatusCode::NOT_FOUND, "{}", route.name);
        assert_ne!(
            response.status(),
            StatusCode::METHOD_NOT_ALLOWED,
            "{}",
            route.name
        );
    }
}

#[tokio::test]
async fn executor_and_viewer_cannot_reach_any_control_plane_mutation() {
    for role in ["executor", "viewer"] {
        let app = build_app(build_test_state_with_auth_role(
            role,
            vec![wildcard_admin_grant()],
        ));
        for route in acteon_server::auth::route_permissions::ROUTES
            .iter()
            .filter(|r| {
                r.permission == Some(acteon_server::auth::role::Permission::OperationsManage)
            })
        {
            let mut path = route.path.clone();
            while let Some(start) = path.find('{') {
                let end = path[start..].find('}').unwrap() + start;
                path.replace_range(start..=end, "test");
            }
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(route.method.as_str())
                        .uri(&path)
                        .header("Authorization", "Bearer test-raw-key")
                        .header("Content-Type", "application/json")
                        .body(Body::from("not-json"))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                StatusCode::FORBIDDEN,
                "{role}: {}",
                route.name
            );
        }
    }
}

#[tokio::test]
async fn executor_dispatch_uses_credential_context_and_restricts_operations() {
    let app = build_app(build_test_state_with_auth_role(
        "executor",
        vec![default_test_grant()],
    ));
    assert_eq!(
        dispatch_with_key(app.clone(), &test_action()).await,
        StatusCode::OK
    );
    for action in [
        action_for("other", "tenant-1", "email", "send_email"),
        action_for("notifications", "other", "email", "send_email"),
        action_for("notifications", "tenant-1", "other", "send_email"),
        action_for("notifications", "tenant-1", "email", "other"),
    ] {
        assert_eq!(
            dispatch_with_key(app.clone(), &action).await,
            if action.namespace.as_str() == "notifications" && action.tenant.as_str() == "tenant-1"
            {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::OK
            }
        );
    }
}

#[tokio::test]
async fn executor_rpc_cannot_bypass_rest_push_configuration_permissions() {
    let state = build_test_state_with_auth_role("executor", vec![a2a_grant(None)]);
    let app = build_app(state.clone());
    for method in [
        "tasks/pushNotificationConfig/set",
        "tasks/pushNotificationConfig/delete",
    ] {
        // A permitted submission preceding a forbidden notification must not run.
        let body = serde_json::json!([
            {"jsonrpc":"2.0", "id":1, "method":"message/send", "params":{"message":{
                "messageId":"test", "role":"user", "parts":[{"kind":"text", "text":"must not be submitted"}]
            }}},
            {"jsonrpc":"2.0", "method":method, "params":{}},
        ]);
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/a2a")
                    .header("Authorization", "Bearer test-raw-key")
                    .header("Content-Type", "application/json")
                    .body(Body::from(http_input(&body).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert!(String::from_utf8_lossy(&bytes).contains("OperationsManage"));
        assert!(
            state
                .gateway
                .as_ref()
                .state_store()
                .scan_keys_by_kind(acteon_state::KeyKind::A2aTask)
                .await
                .unwrap()
                .is_empty()
        );
    }
}

#[tokio::test]
async fn existing_jwt_uses_reloaded_role_and_grants_and_rejects_removed_user() {
    use acteon_server::auth::config::UserConfig;
    use argon2::password_hash::{PasswordHasher, SaltString};
    let mut config = AuthFileConfig {
        authority_revision: None,
        settings: AuthSettings {
            jwt_secret: SecretString::new("test-jwt-secret-32-bytes-long!!!!".to_string().into()),
            jwt_expiry_seconds: 3600,
        },
        users: vec![UserConfig {
            scope: acteon_core::TenantContext::new("notifications", "tenant-1"),
            authority_id: None,
            username: "human".into(),
            principal: None,
            password_hash: SecretString::new(
                argon2::Argon2::default()
                    .hash_password(
                        b"password",
                        &SaltString::encode_b64(b"test-salt-for-role").unwrap(),
                    )
                    .unwrap()
                    .to_string()
                    .into(),
            ),
            role: "operator".into(),
            grants: vec![wildcard_admin_grant()],
        }],
        api_keys: vec![],
    };
    let state = build_test_state(vec![]);
    let auth = AuthProvider::new(&config, Arc::new(MemoryStateStore::new())).unwrap();
    let (token, _) = auth.login("human", "password").await.unwrap();
    assert_eq!(
        auth.validate_jwt(&token).await.unwrap().role,
        acteon_server::auth::role::Role::Operator
    );
    config.users[0].role = "executor".into();
    config.users[0].grants = vec![default_test_grant()];
    auth.reload(&config).await.unwrap();
    let identity = auth.validate_jwt(&token).await.unwrap();
    assert_eq!(identity.role, acteon_server::auth::role::Role::Executor);
    assert!(!identity.is_authorized("other", "notifications", "email", "send_email"));
    let mut state = state;
    state.auth = Some(Arc::new(auth));
    let app = build_app(state.clone());
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/quotas")
                .header("Authorization", format!("Bearer {token}"))
                .header("Content-Type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    config.users.clear();
    state.auth.as_ref().unwrap().reload(&config).await.unwrap();
    assert!(
        state
            .auth
            .as_ref()
            .unwrap()
            .validate_jwt(&token)
            .await
            .is_err()
    );
}

#[cfg(feature = "bus")]
#[tokio::test]
async fn executor_can_heartbeat_self_and_message_peer_without_registry_authority() {
    let mut grant = wildcard_admin_grant();
    grant.agent_id = Some("runtime".into());
    grant.namespaces = vec!["operations".into()];
    grant.tenants = vec!["acme".into()];
    let mut state = build_test_state_with_auth_role("admin", vec![grant.clone()]);
    let backend = acteon_bus::MemoryBackend::new();
    state.bus_backend = Some(backend.clone());
    let app = build_app(state.clone());
    async fn call(
        app: axum::Router,
        method: &str,
        path: &str,
        body: serde_json::Value,
    ) -> StatusCode {
        app.oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("Authorization", "Bearer test-raw-key")
                .header("Content-Type", "application/json")
                .body(Body::from(http_input(&body).to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
    }
    for agent in ["runtime", "peer"] {
        let status = call(
            app.clone(),
            "POST",
            "/v1/bus/agents",
            serde_json::json!({
                "agent_id":agent,"namespace":"operations","tenant":"acme",
                "capabilities":["diagnose"]
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
    }
    state
        .auth
        .as_ref()
        .unwrap()
        .reload(&AuthFileConfig {
            authority_revision: None,
            settings: AuthSettings {
                jwt_secret: SecretString::new("unchanged-secret".to_string().into()),
                jwt_expiry_seconds: 3600,
            },
            users: vec![],
            api_keys: vec![ApiKeyConfig {
                scope: acteon_core::TenantContext::new("operations", "acme"),
                authority_id: None,
                name: "test-key".into(),
                principal: None,
                key_hash: SecretString::new(hash_api_key("test-raw-key").into()),
                role: "executor".into(),
                grants: vec![grant],
            }],
        })
        .await
        .unwrap();
    assert_eq!(
        call(
            app.clone(),
            "POST",
            "/v1/bus/agents/runtime/heartbeat",
            serde_json::json!({})
        )
        .await,
        StatusCode::OK
    );
    assert_eq!(
        call(
            app.clone(),
            "POST",
            "/v1/bus/agents/peer/heartbeat",
            serde_json::json!({})
        )
        .await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            app.clone(),
            "POST",
            "/v1/bus/agents/peer/send",
            serde_json::json!({"payload":{"request":"diagnose"}})
        )
        .await,
        StatusCode::OK
    );
    assert_eq!(backend.log_len("operations.acme.agents-inbox"), 1);
    // Runtime metadata reads remain usable with explicit grants, whether scoped
    // or unfiltered; they do not grant schema/registry administration.
    for path in [
        "/v1/bus/schemas",
        "/v1/bus/schemas",
        "/v1/bus/agents/peer",
        "/v1/bus/approvals",
    ] {
        assert_eq!(
            call(app.clone(), "GET", path, serde_json::Value::Null).await,
            StatusCode::OK
        );
    }

    assert_eq!(
        call(
            app.clone(),
            "PUT",
            "/v1/bus/agents/peer/admin-state",
            serde_json::json!({"admin_state":"active"})
        )
        .await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            app,
            "PUT",
            "/v1/bus/agents/peer",
            serde_json::json!({"capabilities":["unrestricted"]})
        )
        .await,
        StatusCode::FORBIDDEN
    );
    let raw = state
        .gateway
        .as_ref()
        .state_store()
        .get(&acteon_state::StateKey::new(
            "operations",
            "acme",
            acteon_state::KeyKind::BusAgent,
            "peer",
        ))
        .await
        .unwrap()
        .unwrap();
    let peer: acteon_core::Agent = serde_json::from_str(&raw).unwrap();
    assert_eq!(peer.capabilities, vec!["diagnose"]);
    assert!(peer.last_heartbeat_at.is_none());
}

#[tokio::test]
async fn executor_a2a_submission_creates_a_real_durable_task() {
    let state = build_test_state_with_auth_role("executor", vec![a2a_grant(None)]);
    let app = build_app(state.clone());
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/a2a/v1/message:send")
                .header("Authorization", "Bearer test-raw-key")
                .header("Content-Type", "application/json")
                .body(Body::from(
                    serde_json::json!({"message":{
                        "messageId":"executor-message", "role":"user", "parts":[{"kind":"text", "text":"diagnose"}]
                    }})
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let first_cursor = response
        .headers()
        .get(axum::http::header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let task: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(task["status"]["state"], "submitted");
    let engine = acteon_gateway::TaskEngine::new(state.gateway.as_ref().state_store().clone());
    let task_id = task["id"].as_str().unwrap();
    assert!(
        engine
            .get_task(&acteon_gateway::TaskScope::new("agents", "acme"), task_id)
            .await
            .unwrap()
            .is_some()
    );
    let mut progress = acteon_core::TaskMessage::text(
        "executor-progress",
        acteon_core::TaskRole::Agent,
        "working",
    );
    progress.task_id = Some(task_id.to_string());
    engine
        .append_history(
            &acteon_gateway::TaskScope::new("agents", "acme"),
            task_id,
            progress,
        )
        .await
        .unwrap();
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/a2a/v1/tasks/{task_id}"))
                .header("Authorization", "Bearer test-raw-key")
                .header(axum::http::header::IF_NONE_MATCH, &first_cursor)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let second_cursor = response
        .headers()
        .get(axum::http::header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert_ne!(first_cursor, second_cursor);
    let trimmed = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/a2a/v1/tasks/{task_id}?historyLength=1"))
                .header("Authorization", "Bearer test-raw-key")
                .header(axum::http::header::IF_NONE_MATCH, &second_cursor)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(trimmed.status(), StatusCode::OK);
    assert_ne!(trimmed.headers()[axum::http::header::ETAG], second_cursor);
    let response = app
        .oneshot(
            Request::builder()
                .uri(format!("/a2a/v1/tasks/{task_id}"))
                .header("Authorization", "Bearer test-raw-key")
                .header(axum::http::header::IF_NONE_MATCH, &second_cursor)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(response.headers()[axum::http::header::ETAG], second_cursor);
}

#[tokio::test]
async fn viewer_does_not_gain_existing_execution_scoped_bus_or_a2a_reads() {
    let app = build_app(build_test_state_with_auth_role(
        "viewer",
        vec![wildcard_admin_grant()],
    ));
    for path in [
        "/v1/bus/schemas",
        "/v1/bus/agents/peer",
        "/v1/bus/conversations/thread/messages",
        "/v1/bus/agents/peer/card",
        "/a2a/v1/tasks/task",
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header("Authorization", "Bearer test-raw-key")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
    }
}

#[tokio::test]
async fn stable_principal_survives_rotation_and_binds_durable_replay() {
    let mut state = build_test_state(vec![]);
    let config = principal_key_config("key-old", "raw-old", "detector");
    let auth = Arc::new(AuthProvider::new(&config, Arc::new(MemoryStateStore::new())).unwrap());
    state.auth = Some(auth.clone());
    let app = build_app(state);
    let request = |key: &str, action: &Action| {
        Request::builder()
            .method("POST")
            .uri("/v1/dispatch?durable=true")
            .header("X-API-Key", key)
            .header("Content-Type", "application/json")
            .body(Body::from(serde_json::to_vec(&http_input(action)).unwrap()))
            .unwrap()
    };
    let mut action = Action::new(
        "notifications",
        "test-tenant",
        "email",
        "send_email",
        serde_json::json!({"ok":true}),
    )
    .with_dedup_key("principal-rotation");
    action
        .metadata
        .labels
        .insert("principal".into(), "forged-actor".into());
    let response = app
        .clone()
        .oneshot(request("raw-old", &action))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let first: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(first["receipt"]["caller"]["principal"]["id"], "detector");
    assert_eq!(first["receipt"]["caller"]["id"], "key-old");
    auth.reload(&principal_key_config("key-new", "raw-new", "detector"))
        .await
        .unwrap();
    assert!(auth.authenticate_api_key("raw-old").await.is_none());
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/auth/identity")
                .header("X-API-Key", "raw-new")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let current: acteon_core::CredentialIdentity = serde_json::from_slice(&body).unwrap();
    assert_eq!(current.credential_id, "key-new");
    assert_eq!(current.principal.unwrap().id(), "detector");
    let response = app
        .clone()
        .oneshot(request("raw-new", &action))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let replay: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(replay["replayed"], true);
    assert_eq!(replay["receipt"]["caller"], first["receipt"]["caller"]);
    let mut narrowed = principal_key_config("key-new", "raw-new", "detector");
    narrowed.api_keys[0].grants[0].actions = vec!["different-action".into()];
    auth.reload(&narrowed).await.unwrap();
    assert_eq!(
        app.clone()
            .oneshot(request("raw-new", &action))
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    auth.reload(&principal_key_config("key-new", "raw-new", "other-actor"))
        .await
        .unwrap();
    assert_eq!(
        app.oneshot(request("raw-new", &action))
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn changed_principal_binding_invalidates_existing_jwt_without_retargeting_actor() {
    use acteon_server::auth::config::UserConfig;
    use argon2::password_hash::{PasswordHasher, SaltString};
    let mut config = principal_key_config("unused", "unused", "service");
    config.users.push(UserConfig {
        scope: acteon_core::TenantContext::new("notifications", "tenant-1"),
        authority_id: None,
        username: "human".into(),
        principal: Some(
            acteon_core::PrincipalIdentity::new("person-a", acteon_core::PrincipalKind::Human)
                .unwrap(),
        ),
        password_hash: SecretString::new(
            argon2::Argon2::default()
                .hash_password(
                    b"password",
                    &SaltString::encode_b64(b"test-principal-salt").unwrap(),
                )
                .unwrap()
                .to_string()
                .into(),
        ),
        role: "executor".into(),
        grants: vec![wildcard_admin_grant()],
    });
    let auth = AuthProvider::new(&config, Arc::new(MemoryStateStore::new())).unwrap();
    let (token, _) = auth.login("human", "password").await.unwrap();
    assert_eq!(
        auth.validate_jwt(&token)
            .await
            .unwrap()
            .principal
            .unwrap()
            .id(),
        "person-a"
    );
    config.users[0].role = "viewer".into();
    auth.reload(&config).await.unwrap();
    assert_eq!(
        auth.validate_jwt(&token).await.unwrap().role,
        acteon_server::auth::role::Role::Viewer
    );
    config.users[0].principal = Some(
        acteon_core::PrincipalIdentity::new("person-b", acteon_core::PrincipalKind::Human).unwrap(),
    );
    auth.reload(&config).await.unwrap();
    assert!(auth.validate_jwt(&token).await.is_err());
    let (fresh, _) = auth.login("human", "password").await.unwrap();
    assert_eq!(
        auth.validate_jwt(&fresh)
            .await
            .unwrap()
            .principal
            .unwrap()
            .id(),
        "person-b"
    );
    config.users[0].principal = None;
    auth.reload(&config).await.unwrap();
    assert!(auth.validate_jwt(&fresh).await.is_err());
    let (legacy, _) = auth.login("human", "password").await.unwrap();
    config.users[0].principal = Some(
        acteon_core::PrincipalIdentity::new("person-b", acteon_core::PrincipalKind::Human).unwrap(),
    );
    auth.reload(&config).await.unwrap();
    assert!(auth.validate_jwt(&legacy).await.is_err());
}

#[tokio::test]
async fn principal_configuration_errors_leave_current_auth_tables_intact() {
    let config = principal_key_config("key", "raw", "actor");
    let auth = AuthProvider::new(&config, Arc::new(MemoryStateStore::new())).unwrap();
    let mut conflict = principal_key_config("key", "raw", "actor");
    conflict.api_keys.push(ApiKeyConfig {
        scope: acteon_core::TenantContext::new("notifications", "tenant-1"),
        authority_id: None,
        name: "other".into(),
        key_hash: SecretString::new(hash_api_key("other").into()),
        role: "executor".into(),
        grants: vec![],
        principal: Some(
            acteon_core::PrincipalIdentity::new("actor", acteon_core::PrincipalKind::Agent)
                .unwrap(),
        ),
    });
    assert!(auth.reload(&conflict).await.is_err());
    assert_eq!(
        auth.authenticate_api_key("raw")
            .await
            .unwrap()
            .principal
            .unwrap()
            .kind(),
        acteon_core::PrincipalKind::Service
    );
    conflict.api_keys.pop();
    conflict.api_keys[0].role = "typo".into();
    assert!(auth.reload(&conflict).await.is_err());
    assert!(auth.authenticate_api_key("raw").await.is_some());
    conflict.api_keys[0].role = "executor".into();
    let mut duplicate = principal_key_config("other", "raw", "other-actor");
    duplicate.api_keys.append(&mut conflict.api_keys);
    assert!(auth.reload(&duplicate).await.is_err());
}

#[tokio::test]
async fn identity_endpoint_reports_only_the_authenticated_enrollment() {
    let mut state = build_test_state(vec![]);
    let mut config = principal_key_config("detector-key", "raw-enrolled", "detector");
    config.api_keys[0].authority_id = Some("credential/detector-v1".into());
    state.auth = Some(Arc::new(
        AuthProvider::new(&config, Arc::new(MemoryStateStore::new())).unwrap(),
    ));
    let app = build_app(state);
    let response = app
        .oneshot(
            Request::builder()
                .uri("/v1/auth/identity")
                .header("X-API-Key", "raw-enrolled")
                .header("X-Authority-ID", "credential/forged")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["authority_id"], "credential/detector-v1");
    assert_eq!(body["principal"]["id"], "detector");
    assert!(
        !String::from_utf8(bytes.to_vec())
            .unwrap()
            .contains("raw-enrolled")
    );
}

#[tokio::test]
async fn provider_history_route_requires_private_authentication_even_without_auth_configuration() {
    let app = acteon_server::api::router(build_test_state(Vec::new()));
    let response = app
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/v1/governance/executions/{}",
                    uuid::Uuid::new_v4()
                ))
                .header("x-acteon-principal", "operator")
                .header("x-acteon-role", "operator")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let error: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(error["code"], "private_authentication_required");
}

#[tokio::test]
async fn timeline_api_tenant_scope_and_revision_contract() {
    use acteon_timeline::{
        TimelineService, config::TimelineConfig, ledger::DiskLedger, memory::MemoryTimelineStore,
    };
    let directory =
        std::env::temp_dir().join(format!("acteon-timeline-api-{}", uuid::Uuid::new_v4()));
    let mut state = build_test_state_with_auth_role(
        "operator",
        vec![Grant {
            tenants: vec!["acme".into()],
            namespaces: vec!["deployments".into()],
            providers: vec!["*".into()],
            actions: vec!["*".into()],
            agent_id: None,
        }],
    );
    state.timeline = Some(Arc::new(
        TimelineService::new(
            Arc::new(MemoryTimelineStore::default()),
            Arc::new(DiskLedger::open(&directory, 10_000_000).unwrap()),
            state.gateway.as_ref().state_store().clone(),
            TimelineConfig::default(),
            None,
        )
        .unwrap(),
    ));
    // Use authenticated middleware conventions from this integration suite.
    let app = acteon_server::api::router(state);
    let request = serde_json::json!({"scope":{"namespace":"deployments","tenant":"acme"},"change":{"schemaVersion":1,"changeId":"one","source":"test","eventId":"a","revision":1,"operation":"create","after":{"eventGroup":"cluster","occurredAt":"2026-01-01T00:00:00Z","eventType":"ready","attributes":{"id":"literal-uuid"}}}});
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/timeline/changes")
                .header("content-type", "application/json")
                .header("authorization", "Bearer test-raw-key")
                .body(Body::from(http_input(&request).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let request =
        serde_json::json!({"scope":{"namespace":"deployments","tenant":"other"},"query":{}});
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/timeline/query")
                .header("content-type", "application/json")
                .header("authorization", "Bearer test-raw-key")
                .body(Body::from(request.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    for (filter, expected) in [
        (
            r#"attributes.id == "literal-uuid" || eventId == "missing""#,
            StatusCode::OK,
        ),
        ("attributes.attempt > 3", StatusCode::BAD_REQUEST),
    ] {
        let request = serde_json::json!({"scope":{"namespace":"deployments","tenant":"acme"},"query":{"filter":filter}});
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/timeline/query")
                    .header("content-type", "application/json")
                    .header("authorization", "Bearer test-raw-key")
                    .body(Body::from(http_input(&request).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
        if expected == StatusCode::OK {
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let page: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(page["events"][0]["eventId"], "a");
        }
    }
    drop(app);
    std::fs::remove_dir_all(directory).unwrap();
}
