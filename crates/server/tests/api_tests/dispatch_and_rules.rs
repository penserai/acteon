use super::*;

#[tokio::test]
async fn memory_events_http_scope_is_literal() {
    literal_event_scope_contract(Arc::new(MemoryStateStore::new())).await;
}

#[cfg(feature = "postgres")]
#[tokio::test]
#[ignore = "requires DATABASE_URL; isolated table prefix"]
async fn postgres_events_http_scope_is_literal() {
    use acteon_state_postgres::{PostgresConfig, PostgresStateStore};
    let config = PostgresConfig {
        url: std::env::var("DATABASE_URL").unwrap(),
        table_prefix: format!("literal_http_{}_", uuid::Uuid::new_v4().simple()),
        ..PostgresConfig::default()
    };
    literal_event_scope_contract(Arc::new(
        PostgresStateStore::new(config.clone()).await.unwrap(),
    ))
    .await;
    let pool = sqlx::PgPool::connect(&config.url).await.unwrap();
    for suffix in ["state", "locks", "timeout_index", "chain_ready_index"] {
        sqlx::query(&format!(
            "DROP TABLE public.{}{suffix}",
            config.table_prefix
        ))
        .execute(&pool)
        .await
        .unwrap();
    }
    pool.close().await;
}

#[cfg(feature = "redis")]
#[tokio::test]
#[ignore = "requires REDIS_URL; isolated key prefix"]
async fn redis_events_http_scope_is_literal() {
    let store = acteon_state_redis::RedisStateStore::new(&acteon_state_redis::RedisConfig {
        url: std::env::var("REDIS_URL").unwrap(),
        prefix: format!("literal-http-{}", uuid::Uuid::new_v4()),
        ..acteon_state_redis::RedisConfig::default()
    })
    .unwrap();
    literal_event_scope_contract(Arc::new(store)).await;
}

// -- Tests ----------------------------------------------------------------

#[cfg(feature = "bus")]
#[tokio::test]
async fn schema_rejected_bus_approval_cannot_escape_through_recovery() {
    use acteon_bus::BusBackend;
    use acteon_core::{BusApproval, Conversation, Schema, ToolCall, Topic};
    use acteon_state::{KeyKind, StateKey};

    let mut state = build_test_state(vec![]);
    let backend = acteon_bus::MemoryBackend::new();
    state.bus_backend = Some(backend.clone());
    let store = state.gateway.as_ref().state_store().clone();
    let conversation = Conversation::new("approval-thread", "default", "default");
    let mut topic = Topic::new("conversations-events", "default", "default");
    topic.schema_subject = Some("approval-envelope".into());
    topic.schema_version = Some(1);
    backend.create_topic(&topic).await.unwrap();
    let schema = Schema::new(
        "approval-envelope",
        1,
        "default",
        "default",
        serde_json::json!(false),
    );
    let now = Utc::now();
    let approval: BusApproval = serde_json::from_value(serde_json::json!({
        "approval_id": "schema-gate",
        "namespace": "default", "tenant": "default", "kind": "operator_approval",
        "conversation_id": conversation.conversation_id,
        "envelope": {"kind": "tool_call", "payload": ToolCall::new("call-1", "billing.refund", serde_json::json!({"amount": 42}))},
        "status": "pending", "created_at": now, "expires_at": now + chrono::Duration::hours(1),
    })).unwrap();
    for (kind, id, value) in [
        (
            KeyKind::BusTopic,
            topic.kafka_topic_name(),
            serde_json::to_string(&topic).unwrap(),
        ),
        (
            KeyKind::BusSchema,
            schema.id(),
            serde_json::to_string(&schema).unwrap(),
        ),
        (
            KeyKind::BusConversation,
            conversation.conversation_id.clone(),
            serde_json::to_string(&conversation).unwrap(),
        ),
        (
            KeyKind::BusApproval,
            approval.approval_id.clone(),
            serde_json::to_string(&approval).unwrap(),
        ),
    ] {
        store
            .set(&StateKey::new("default", "default", kind, id), &value, None)
            .await
            .unwrap();
    }
    let app = build_app(state);
    let request = |decided_by| {
        Request::builder()
            .method("POST")
            .uri("/v1/bus/approvals/schema-gate/approve")
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({"decided_by": decided_by}).to_string(),
            ))
            .unwrap()
    };
    let response = app
        .clone()
        .oneshot(request("first-operator"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let error: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(error["subject"], "approval-envelope");
    assert_eq!(error["version"], 1);
    assert!(!error["issues"].as_array().unwrap().is_empty());
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/bus/approvals/schema-gate")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let blocked: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(blocked["status"], "approving");
    assert!(
        blocked["delivery_error"]
            .as_str()
            .is_some_and(|message| message.contains("approval-envelope"))
    );
    let shared: acteon_bus::SharedBackend = backend.clone();
    acteon_server::bus_reconciler::run_once(&*store, &shared, Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(backend.log_len(&topic.kafka_topic_name()), 0);

    // Fix the binding, then explicitly retry. The original decision is retained.
    let replacement = Schema::new(
        "approval-envelope",
        2,
        "default",
        "default",
        serde_json::json!(true),
    );
    store
        .set(
            &StateKey::new("default", "default", KeyKind::BusSchema, replacement.id()),
            &serde_json::to_string(&replacement).unwrap(),
            None,
        )
        .await
        .unwrap();
    topic.schema_version = Some(2);
    store
        .set(
            &StateKey::new(
                "default",
                "default",
                KeyKind::BusTopic,
                topic.kafka_topic_name(),
            ),
            &serde_json::to_string(&topic).unwrap(),
            None,
        )
        .await
        .unwrap();
    // A repaired binding alone must not silently resume a blocked delivery.
    assert_eq!(
        acteon_server::bus_reconciler::run_once(&*store, &shared, Duration::ZERO)
            .await
            .unwrap(),
        0
    );
    assert_eq!(backend.log_len(&topic.kafka_topic_name()), 0);
    let response = app.oneshot(request("retry-operator")).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let result: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(result["approval"]["decided_by"], "first-operator");
    assert_eq!(result["approval"]["status"], "approved");
    assert!(result["approval"]["delivery_error"].is_null());
    assert_eq!(result["receipt"]["call_id"], "call-1");
    assert_eq!(backend.log_len(&topic.kafka_topic_name()), 1);
}

#[cfg(feature = "bus")]
#[tokio::test]
async fn approval_http_reports_publication_without_inventing_finalization() {
    use acteon_bus::BusBackend;
    use acteon_core::{BusApproval, Conversation, Topic};
    use acteon_state::testing::faults::{FaultStore, FaultTiming, WriteOperation};
    use acteon_state::{KeyKind, StateKey};
    for timing in [FaultTiming::Before, FaultTiming::After] {
        let mut state = build_test_state(vec![]);
        let store = Arc::new(MemoryStateStore::new());
        let faults = Arc::new(FaultStore::new(store.clone()));
        let gateway = GatewayBuilder::new()
            .state(faults.clone())
            .lock(Arc::new(MemoryDistributedLock::new()))
            .build()
            .unwrap();
        state.metrics = gateway.metrics_arc();
        state.gateway = Arc::new(gateway);
        let backend = acteon_bus::MemoryBackend::new();
        state.bus_backend = Some(backend.clone());
        let topic = Topic::new("conversations-events", "default", "default");
        backend.create_topic(&topic).await.unwrap();
        let conversation = Conversation::new("thread-1", "default", "default");
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../clients/contract-fixtures/bus-approvals.json"
        ))
        .unwrap();
        // Deserialize a legacy-compatible approval with absent optional storage
        // fields; the shared fixture is also consumed by every client and UI.
        let mut approval: BusApproval =
            serde_json::from_value(fixture["uncertain"]["approval"].clone()).unwrap();
        approval.namespace = "default".into();
        approval.tenant = "default".into();
        for (kind, id, raw) in [
            (
                KeyKind::BusApproval,
                approval.approval_id.clone(),
                serde_json::to_string(&approval).unwrap(),
            ),
            (
                KeyKind::BusTopic,
                topic.kafka_topic_name(),
                serde_json::to_string(&topic).unwrap(),
            ),
            (
                KeyKind::BusConversation,
                conversation.conversation_id.clone(),
                serde_json::to_string(&conversation).unwrap(),
            ),
        ] {
            store
                .set(&StateKey::new("default", "default", kind, id), &raw, None)
                .await
                .unwrap();
        }
        faults
            .fail_after_matches(
                KeyKind::BusApproval,
                WriteOperation::CompareAndSwap,
                timing,
                1,
            )
            .unwrap();
        let response = build_app(state).oneshot(Request::builder()
            .method("POST").uri("/v1/bus/approvals/appr-1/approve")
            .header("content-type", "application/json")
            .body(Body::from(serde_json::json!({"decided_by":"retry-operator", "decision_note":"replacement note"}).to_string())).unwrap()
        ).await.unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let result: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(result["approval"]["status"], "approving");
        assert_eq!(result["approval"]["decided_by"], "original-operator");
        assert_eq!(
            result["approval"]["decided_at"],
            fixture["uncertain"]["approval"]["decided_at"]
        );
        assert!(result["approval"]["decision_note"].is_null());
        assert!(result["approval"]["produced_offset"].is_null());
        assert_eq!(result["receipt"]["offset"], 0);
        assert_eq!(backend.log_len(&topic.kafka_topic_name()), 1);
        assert_eq!(faults.consumed(), 1);
    }
}

#[tokio::test]
async fn quota_contract_honors_disabled_creation_and_complete_updates() {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../clients/contract-fixtures/quotas.json"
    ))
    .unwrap();
    let app = build_app(build_test_state(vec![]));
    let request = |method, uri: &str, body: &serde_json::Value| {
        Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let response = app
        .clone()
        .oneshot(request("POST", "/v1/quotas", &fixture["create"]))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let created: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    for (field, expected) in fixture["create"].as_object().unwrap() {
        assert_eq!(&created[field], expected, "create field {field}");
    }
    let path = format!("/v1/quotas/{}", created["id"].as_str().unwrap());
    let response = app
        .clone()
        .oneshot(request("GET", &path, &serde_json::Value::Null))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let fetched: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(fetched["enabled"], false);
    let response = app
        .clone()
        .oneshot(request("PUT", &path, &fixture["update"]))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let response = app
        .clone()
        .oneshot(request("GET", &path, &serde_json::Value::Null))
        .await
        .unwrap();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let updated: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    for (field, expected) in fixture["update"].as_object().unwrap() {
        if field == "labels" {
            assert!(
                updated.get(field).is_none(),
                "empty labels are omitted in responses"
            );
        } else {
            assert_eq!(&updated[field], expected, "update field {field}");
        }
    }
    let response = app
        .clone()
        .oneshot(request("PUT", &path, &fixture["immutable_update"]))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let response = app
        .oneshot(request("POST", "/v1/quotas", &fixture["legacy_create"]))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let legacy: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(legacy["enabled"], true);
}

#[tokio::test]
async fn quota_updates_reject_zero_limits_without_mutating_the_policy() {
    let app = build_app(build_test_state(vec![]));
    let create = Request::builder()
        .method("POST")
        .uri("/v1/quotas")
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::json!({
                "max_actions": 10,
                "window": "daily",
                "overage_behavior": "block"
            })
            .to_string(),
        ))
        .unwrap();
    let response = app.clone().oneshot(create).await.unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let created: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let path = format!("/v1/quotas/{}", created["id"].as_str().unwrap());

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(&path)
                .header("content-type", "application/json")
                .body(Body::from(r#"{"max_actions":0}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let response = app
        .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let fetched: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(fetched["max_actions"], 10);
}

#[tokio::test]
async fn quota_scope_updates_cannot_create_a_duplicate_policy() {
    let app = build_app(build_test_state(vec![]));
    let mut ids = Vec::new();
    for per_principal in [false, true] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/quotas")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({
                            "max_actions": 10,
                            "window": "daily",
                            "overage_behavior": "block",
                            "per_principal": per_principal
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let created: serde_json::Value = serde_json::from_slice(&body).unwrap();
        ids.push(created["id"].as_str().unwrap().to_owned());
    }

    let response = app
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/v1/quotas/{}", ids[0]))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"per_principal":true}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
}

#[tokio::test]
async fn quota_creation_rejects_unknown_fields() {
    let app = build_app(build_test_state(vec![]));
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/quotas")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"max_actions":10,"window":"daily","overage_behavior":"block","enabeld":false}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn concurrent_duplicate_quota_creation_commits_one_indexed_policy() {
    let app = build_app(build_test_state(vec![]));
    let responses = futures::future::join_all((0..16).map(|_| {
        let app = app.clone();
        async move {
            app.oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/quotas")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"max_actions":10,"window":"daily","overage_behavior":"block"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap()
            .status()
        }
    }))
    .await;
    assert_eq!(
        responses
            .iter()
            .filter(|status| **status == StatusCode::CREATED)
            .count(),
        1
    );
    assert_eq!(
        responses
            .iter()
            .filter(|status| **status == StatusCode::CONFLICT)
            .count(),
        15
    );

    let listed = quota_pagination::collect(app, "", false).await;
    assert_eq!(listed["count"], 1);
    assert_eq!(listed["quotas"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn concurrent_quota_updates_merge_against_the_latest_version() {
    let app = build_app(build_test_state(vec![]));
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/quotas")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"max_actions":10,"window":"daily","overage_behavior":"block"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let created: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let path = format!("/v1/quotas/{}", created["id"].as_str().unwrap());

    let updates = futures::future::join_all(
        [
            ("{\"max_actions\":20}", app.clone()),
            ("{\"enabled\":false}", app.clone()),
        ]
        .into_iter()
        .map(|(body, app)| {
            let path = path.clone();
            async move {
                app.oneshot(
                    Request::builder()
                        .method("PUT")
                        .uri(path)
                        .header("content-type", "application/json")
                        .body(Body::from(body))
                        .unwrap(),
                )
                .await
                .unwrap()
                .status()
            }
        }),
    )
    .await;
    assert_eq!(updates, [StatusCode::OK, StatusCode::OK]);

    let response = app
        .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let policy: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(policy["max_actions"], 20);
    assert_eq!(policy["enabled"], false);
}

#[tokio::test]
async fn concurrent_quota_delete_cannot_erase_a_new_index_entry() {
    let app = build_app(build_test_state(vec![]));
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/quotas")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"max_actions":10,"window":"daily","overage_behavior":"block"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let created: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let delete_path = format!("/v1/quotas/{}", created["id"].as_str().unwrap());

    let delete = app.clone().oneshot(
        Request::builder()
            .method("DELETE")
            .uri(delete_path)
            .body(Body::empty())
            .unwrap(),
    );
    let create = app.clone().oneshot(
        Request::builder()
            .method("POST")
            .uri("/v1/quotas")
            .header("content-type", "application/json")
            .body(Body::from(
                r#"{"provider":"email","max_actions":20,"window":"hourly","overage_behavior":"warn"}"#,
            ))
            .unwrap(),
    );
    let (deleted, created) = tokio::join!(delete, create);
    assert_eq!(deleted.unwrap().status(), StatusCode::NO_CONTENT);
    assert_eq!(created.unwrap().status(), StatusCode::CREATED);

    let listed = quota_pagination::collect(app, "", false).await;
    assert_eq!(listed["count"], 1);
    assert_eq!(listed["quotas"][0]["provider"], "email");
}

#[tokio::test]
async fn static_reload_and_api_create_share_one_versioned_quota_index() {
    let state = build_test_state(vec![]);
    let gateway = Arc::clone(&state.gateway);
    let store = gateway.state_store().clone();
    let app = build_app(state);
    let now = Utc::now();
    let static_policy = acteon_core::QuotaPolicy {
        id: "static-email-quota".to_owned(),
        namespace: "default".to_owned(),
        tenant: "default".to_owned(),
        provider: Some("email".to_owned()),
        principal: None,
        per_principal: false,
        max_actions: 20,
        window: acteon_core::QuotaWindow::Hourly,
        overage_behavior: acteon_core::OverageBehavior::Warn,
        enabled: true,
        created_at: now,
        updated_at: now,
        description: None,
        labels: std::collections::HashMap::from([(
            acteon_server::quotas_loader::SOURCE_LABEL_KEY.to_owned(),
            acteon_server::quotas_loader::SOURCE_LABEL_TOML.to_owned(),
        )]),
    };

    let reload = acteon_server::quotas_loader::reconcile(vec![static_policy], &gateway, &store);
    let create = app.clone().oneshot(
        Request::builder()
            .method("POST")
            .uri("/v1/quotas")
            .header("content-type", "application/json")
            .body(Body::from(
                r#"{"max_actions":10,"window":"daily","overage_behavior":"block"}"#,
            ))
            .unwrap(),
    );
    let (report, response) = tokio::join!(reload, create);
    assert_eq!(report.unwrap().upserted, 1);
    assert_eq!(response.unwrap().status(), StatusCode::CREATED);

    let listed = quota_pagination::collect(app, "", false).await;
    assert_eq!(listed["count"], 2);
    let providers: Vec<_> = listed["quotas"]
        .as_array()
        .unwrap()
        .iter()
        .map(|policy| policy.get("provider").and_then(serde_json::Value::as_str))
        .collect();
    assert!(providers.contains(&None));
    assert!(providers.contains(&Some("email")));
}

#[tokio::test]
async fn quota_creation_on_a_cold_replica_keeps_existing_enforcement() {
    let state = build_test_state(vec![]);
    let gateway = state.gateway.clone();
    let store = gateway.state_store().clone();
    let app = build_app(state);
    let now = Utc::now();
    let generic = acteon_core::QuotaPolicy {
        id: "existing-generic".into(),
        namespace: "default".into(),
        tenant: "default".into(),
        provider: None,
        principal: None,
        per_principal: false,
        max_actions: 1,
        window: acteon_core::QuotaWindow::Daily,
        overage_behavior: acteon_core::OverageBehavior::Block,
        enabled: true,
        created_at: now,
        updated_at: now,
        description: None,
        labels: Default::default(),
    };
    acteon_state::quotas::create(store.as_ref(), &generic)
        .await
        .unwrap();
    let response = app.oneshot(Request::builder().method("POST").uri("/v1/quotas")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"provider":"email","max_actions":20,"window":"hourly","overage_behavior":"warn"}"#)).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let action = || Action::new("default", "default", "email", "send", serde_json::json!({}));
    assert!(matches!(
        gateway.dispatch(action(), None).await.unwrap(),
        acteon_core::ActionOutcome::Executed(_)
    ));
    assert!(matches!(
        gateway.dispatch(action(), None).await.unwrap(),
        acteon_core::ActionOutcome::QuotaExceeded { .. }
    ));
    assert_eq!(gateway.quota_policies().len(), 2);
}

#[tokio::test]
async fn static_quota_reload_scope_conflict_leaves_no_orphan_policy() {
    let state = build_test_state(vec![]);
    let gateway = Arc::clone(&state.gateway);
    let store = gateway.state_store().clone();
    let app = build_app(state);
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/quotas")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"max_actions":10,"window":"daily","overage_behavior":"block"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);

    let now = Utc::now();
    let static_id = "conflicting-static-quota";
    let static_policy = acteon_core::QuotaPolicy {
        id: static_id.to_owned(),
        namespace: "default".to_owned(),
        tenant: "default".to_owned(),
        provider: None,
        principal: None,
        per_principal: false,
        max_actions: 20,
        window: acteon_core::QuotaWindow::Hourly,
        overage_behavior: acteon_core::OverageBehavior::Warn,
        enabled: true,
        created_at: now,
        updated_at: now,
        description: None,
        labels: std::collections::HashMap::from([(
            acteon_server::quotas_loader::SOURCE_LABEL_KEY.to_owned(),
            acteon_server::quotas_loader::SOURCE_LABEL_TOML.to_owned(),
        )]),
    };

    let error = acteon_server::quotas_loader::reconcile(vec![static_policy], &gateway, &store)
        .await
        .unwrap_err();
    assert!(
        error.contains("scope conflicts"),
        "unexpected error: {error}"
    );
    let orphan_key = StateKey::new("_system", "_quotas", KeyKind::Quota, static_id);
    assert_eq!(store.get(&orphan_key).await.unwrap(), None);
}

#[tokio::test]
async fn quota_api_labels_cannot_change_static_configuration_ownership() {
    let state = build_test_state(vec![]);
    let gateway = state.gateway.clone();
    let store = gateway.state_store().clone();
    let app = build_app(state);
    let response = app.clone().oneshot(Request::builder().method("POST").uri("/v1/quotas")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"max_actions":10,"window":"daily","overage_behavior":"block","labels":{"_source":"toml"}}"#)).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let parsed: acteon_server::quotas_loader::StaticQuotaFile = toml::from_str(
        r#"
        [[quotas]]
        namespace = "default"
        tenant = "default"
        max_actions = 10
        window = "daily"
        overage_behavior = "block"
    "#,
    )
    .unwrap();
    let policy = acteon_server::quotas_loader::entry_to_policy(parsed.quotas[0].clone()).unwrap();
    let id = policy.id.clone();
    acteon_server::quotas_loader::reconcile(vec![policy], &gateway, &store)
        .await
        .unwrap();
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/v1/quotas/{id}"))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"labels":{"_source":"api"}}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let response = app
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/v1/quotas/{id}"))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"labels":{"team":"ops"}}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let updated = acteon_state::quotas::load(store.as_ref(), &id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated.labels.get("_source").unwrap(), "toml");
    assert_eq!(updated.labels.get("team").unwrap(), "ops");
    let report = acteon_server::quotas_loader::reconcile(vec![], &gateway, &store)
        .await
        .unwrap();
    assert_eq!(report.deleted, 1);
    assert!(
        acteon_state::quotas::load(store.as_ref(), &id)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn quota_structured_windows_and_behaviors_match_native_client_contracts() {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../clients/contract-fixtures/quotas.json"
    ))
    .unwrap();
    for case in fixture["structured"].as_array().unwrap() {
        let app = build_app(build_test_state(vec![]));
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/quotas")
                    .header("content-type", "application/json")
                    .body(Body::from(case["wire_create"].to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let created: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let response = app
            .oneshot(
                Request::builder()
                    .uri(format!("/v1/quotas/{}", created["id"].as_str().unwrap()))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let fetched: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        for (field, expected) in case["wire_response"].as_object().unwrap() {
            if ["id", "created_at", "updated_at"].contains(&field.as_str()) {
                continue;
            }
            assert_eq!(&created[field], expected, "created field {field}");
            assert_eq!(&fetched[field], expected, "fetched field {field}");
        }
    }
}

#[tokio::test]
async fn health_returns_200() {
    let state = build_test_state(vec![]);
    let app = build_app(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/health")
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
    assert_eq!(json["status"], "ok");
    assert!(json["metrics"].is_object());
}

#[tokio::test]
async fn metrics_returns_200() {
    let state = build_test_state(vec![]);
    let app = build_app(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/metrics")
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
    assert_eq!(json["dispatched"], 0);
}

#[tokio::test]
async fn prometheus_alert_rules_returns_generated_yaml() {
    let state = build_test_state(vec![]);
    let app = build_app(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/v1/metrics/alerts/prometheus.yaml")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get("content-type").unwrap(),
        "text/yaml; charset=utf-8"
    );
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let yaml = String::from_utf8(body.to_vec()).unwrap();
    assert!(yaml.starts_with("# Generated by Acteon"));
    assert!(yaml.contains("ActeonMetricsUnavailable"));
}

#[tokio::test]
async fn dispatch_returns_valid_outcome() {
    let state = build_test_state(vec![]);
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
    // No rules means Allow -> Executed
    assert!(
        json.get("Executed").is_some(),
        "expected Executed, got {json}"
    );
}

#[tokio::test]
async fn dispatch_batch_returns_array() {
    let state = build_test_state(vec![]);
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
    assert!(json.is_array());
    assert_eq!(json.as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn dispatch_batch_all_signed_all_verified() {
    let (state, key) = build_test_state_with_signing(false);
    let metrics = Arc::clone(&state.metrics);
    let app = build_app(state);

    let actions = vec![
        sign_action(test_action(), &key),
        sign_action(test_action(), &key),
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
    for entry in arr {
        assert!(
            entry.get("Executed").is_some(),
            "expected Executed, got {entry}"
        );
    }
    assert_eq!(metrics.snapshot().signing_verified, 3);
    assert_eq!(metrics.snapshot().signing_invalid, 0);
}
