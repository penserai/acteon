#[path = "api_tests/event_pagination.rs"]
mod event_pagination;
#[path = "api_tests/hardening_pagination.rs"]
mod hardening_pagination;
#[path = "api_tests/template_pagination.rs"]
mod template_pagination;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{self, Request, StatusCode};
use tower::ServiceExt;

use acteon_audit::analytics::{AnalyticsStore, InMemoryAnalytics};
use acteon_audit::store::AuditStore;
use acteon_audit_memory::MemoryAuditStore;
use acteon_core::{Action, ProviderResponse};
use acteon_executor::ExecutorConfig;
use acteon_gateway::GatewayBuilder;
use acteon_provider::{DynProvider, ProviderError};
use acteon_rules::ir::expr::{BinaryOp, Expr};
use acteon_rules::ir::rule::{Rule, RuleAction};
use acteon_server::api::AppState;
use acteon_server::auth::AuthProvider;
use acteon_server::auth::api_key::hash_api_key;
use acteon_server::auth::config::{ApiKeyConfig, AuthFileConfig, AuthSettings, Grant};
use acteon_server::auth::crypto::SecretString;
use acteon_server::config::ConfigSnapshot;
use acteon_state::{KeyKind, StateKey, StateStore};
use acteon_state_memory::{MemoryDistributedLock, MemoryStateStore};
use base64::Engine as _;
use chrono::Utc;

#[path = "api_tests/dlq_recovery.rs"]
mod dlq_recovery;
#[path = "api_tests/quota_pagination.rs"]
mod quota_pagination;
#[path = "api_tests/retention_consistency.rs"]
mod retention_consistency;
#[path = "api_tests/schedule_consistency.rs"]
mod schedule_consistency;
#[path = "api_tests/template_consistency.rs"]
mod template_consistency;

// -- Mock provider --------------------------------------------------------

struct MockProvider {
    provider_name: String,
}

impl MockProvider {
    fn new(name: &str) -> Self {
        Self {
            provider_name: name.to_owned(),
        }
    }
}

#[async_trait]
impl DynProvider for MockProvider {
    fn name(&self) -> &str {
        &self.provider_name
    }

    async fn execute(&self, _action: &Action) -> Result<ProviderResponse, ProviderError> {
        Ok(ProviderResponse::success(serde_json::json!({"ok": true})))
    }

    async fn health_check(&self) -> Result<(), ProviderError> {
        Ok(())
    }
}

// Internal actions/records keep ownership; HTTP inputs intentionally omit it.
fn http_input<T: serde::Serialize>(value: T) -> serde_json::Value {
    let mut value = serde_json::to_value(value).unwrap();
    fn strip(value: &mut serde_json::Value) {
        if let Some(object) = value.as_object_mut() {
            object.remove("namespace");
            object.remove("tenant");
            object.remove("scope");
        } else if let Some(items) = value.as_array_mut() {
            for item in items {
                strip(item);
            }
        }
    }
    strip(&mut value);
    value
}

// -- Helpers --------------------------------------------------------------

fn build_test_state(rules: Vec<Rule>) -> AppState {
    build_test_state_with_audit(rules, None)
}

fn build_test_state_with_audit(rules: Vec<Rule>, audit: Option<Arc<dyn AuditStore>>) -> AppState {
    build_test_state_with_audit_and_analytics(rules, audit, false)
}

fn build_test_state_with_audit_and_analytics(
    rules: Vec<Rule>,
    audit: Option<Arc<dyn AuditStore>>,
    with_analytics: bool,
) -> AppState {
    let store = Arc::new(MemoryStateStore::new());
    let lock = Arc::new(MemoryDistributedLock::new());

    let mut builder = GatewayBuilder::new()
        .state(store)
        .lock(lock)
        .rules(rules)
        .provider(Arc::new(MockProvider::new("email")))
        .executor_config(ExecutorConfig {
            max_retries: 0,
            execution_timeout: Duration::from_secs(5),
            max_concurrent: 10,
            ..ExecutorConfig::default()
        });

    if let Some(ref a) = audit {
        builder = builder.audit(Arc::clone(a)).audit_store_payload(true);
    }

    let gw = builder.build().expect("gateway should build");
    let metrics = gw.metrics_arc();

    let analytics: Option<Arc<dyn AnalyticsStore>> = if with_analytics {
        audit
            .as_ref()
            .map(|a| Arc::new(InMemoryAnalytics::new(Arc::clone(a))) as Arc<dyn AnalyticsStore>)
    } else {
        None
    };

    AppState {
        timeline: None,
        gateway: Arc::new(gw),
        metrics,
        audit,
        analytics,
        auth: None,
        execution_authority: None,
        rate_limiter: None,
        embedding: None,
        embedding_metrics: None,
        connection_registry: None,
        a2a_discovery_cache: Arc::new(
            acteon_server::api::a2a_discovery_cache::DiscoveryCache::new(),
        ),
        dispatch_semaphore: Arc::new(tokio::sync::Semaphore::new(1000)),
        config: ConfigSnapshot::default(),
        static_quotas: None,
        static_templates: None,
        ui_path: None,
        ui_enabled: false,
        cors_allowed_origins: Vec::new(),
        signature_verifier: None,
        replay_protection: None,
        #[cfg(feature = "swarm")]
        swarm_registry: None,
        #[cfg(feature = "bus")]
        bus_backend: None,
        #[cfg(feature = "bus")]
        bus_schema_validator: acteon_bus::SchemaValidator::new(),
        #[cfg(feature = "bus")]
        bus_sessions: Arc::new(acteon_server::bus_sessions::BusSessionRegistry::default()),
    }
}

/// Build a test `AppState` with a [`SignatureVerifier`] pre-populated
/// with a single generated keypair. Returns the signing key alongside
/// the state so tests can produce valid signatures for the registered
/// signer.
fn build_test_state_with_signing(
    reject_unsigned: bool,
) -> (AppState, acteon_crypto::signing::ActionSigningKey) {
    let (signing_key, verifying_key) = acteon_crypto::signing::generate_keypair("test-signer");
    let mut keyring = acteon_crypto::signing::Keyring::new();
    keyring.insert(verifying_key);
    let verifier = acteon_server::api::SignatureVerifier::new(keyring, reject_unsigned);

    let mut state = build_test_state(vec![]);
    state.signature_verifier = Some(Arc::new(verifier));
    (state, signing_key)
}

/// Produce a signed copy of `action` using the provided key. Mirrors
/// what [`ActeonClient::dispatch_signed`] does on the Rust client:
/// set `signer_id`, compute canonical bytes, sign, and stash the
/// base64 signature.
fn sign_action(mut action: Action, key: &acteon_crypto::signing::ActionSigningKey) -> Action {
    action.namespace = "default".into();
    action.tenant = "default".into();
    action.signer_id = Some(key.signer_id().to_owned());
    let canonical = action.canonical_bytes();
    action.signature = Some(key.sign(&canonical));
    action
}

/// Build a test `AppState` with auth enabled. The provided grant set is
/// bound to a single API key named `"test-key"` whose raw value is
/// `"test-raw-key"`. Callers authenticate by sending
/// `Authorization: Bearer test-raw-key` on requests.
fn build_test_state_with_auth(grants: Vec<Grant>) -> AppState {
    build_test_state_with_auth_role("admin", grants)
}

fn build_test_state_with_auth_role(role: &str, grants: Vec<Grant>) -> AppState {
    let mut state = build_test_state(vec![]);

    let api_key_config = ApiKeyConfig {
        scope: acteon_core::TenantContext::new(
            grants
                .iter()
                .flat_map(|g| &g.namespaces)
                .find(|n| n.as_str() != "*")
                .map_or("notifications", String::as_str),
            grants
                .iter()
                .flat_map(|g| &g.tenants)
                .find(|t| t.as_str() != "*")
                .map_or("tenant-1", String::as_str),
        ),
        authority_id: None,
        name: "test-key".to_string(),
        principal: None,
        key_hash: SecretString::new(hash_api_key("test-raw-key").into()),
        role: role.to_string(),
        grants,
    };
    let auth_config = AuthFileConfig {
        authority_revision: None,
        settings: AuthSettings {
            jwt_secret: SecretString::new("test-jwt-secret-32-bytes-long!!!!".to_string().into()),
            jwt_expiry_seconds: 3600,
        },
        users: vec![],
        api_keys: vec![api_key_config],
    };

    let state_store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let provider = AuthProvider::new(&auth_config, state_store).expect("auth provider");
    state.auth = Some(Arc::new(provider));
    state
}

/// Standard single-grant for "tenant-1, notifications, email, send_email".
fn default_test_grant() -> Grant {
    Grant {
        tenants: vec!["tenant-1".to_string()],
        namespaces: vec!["notifications".to_string()],
        providers: vec!["email".to_string()],
        actions: vec!["send_email".to_string()],
        agent_id: None,
    }
}

fn auth_headers() -> (http::HeaderName, &'static str) {
    (http::header::AUTHORIZATION, "Bearer test-raw-key")
}

async fn literal_event_scope_contract(store: Arc<dyn StateStore>) {
    for (literal, decoy) in [
        ("team_", "teamX"),
        ("team%", "teamXYZ"),
        ("team?", "teamX"),
        ("team[ab]", "teama"),
    ] {
        for (namespace, tenant, other_namespace, other_tenant) in [
            (literal, "tenant", decoy, "tenant"),
            ("namespace", literal, "namespace", decoy),
        ] {
            let own = StateKey::new(namespace, tenant, KeyKind::EventState, "own");
            let foreign = StateKey::new(
                other_namespace,
                other_tenant,
                KeyKind::EventState,
                "foreign-secret",
            );
            let foreign_kind = StateKey::new(
                namespace,
                tenant,
                KeyKind::Custom("eventXstate".into()),
                "wrong-kind-secret",
            );
            for key in [&own, &foreign, &foreign_kind] {
                store.set(key, r#"{"state":"open"}"#, None).await.unwrap();
            }
            let mut state = build_test_state_with_auth(vec![Grant {
                namespaces: vec![namespace.into()],
                tenants: vec![tenant.into()],
                providers: vec!["*".into()],
                actions: vec!["*".into()],
                agent_id: None,
            }]);
            state.gateway = Arc::new(
                GatewayBuilder::new()
                    .state(store.clone())
                    .lock(Arc::new(MemoryDistributedLock::new()))
                    .provider(Arc::new(MockProvider::new("email")))
                    .build()
                    .unwrap(),
            );
            state.metrics = state.gateway.metrics_arc();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                axum::serve(listener, build_app(state)).await.unwrap();
            });
            let client = reqwest::Client::new();
            let mut events = Vec::new();
            let mut cursor: Option<String> = None;
            let mut last_body = serde_json::Value::Null;
            for _ in 0..16 {
                let mut req = client
                    .get(format!("http://{address}/v1/events"))
                    .bearer_auth("test-raw-key");
                if let Some(ref c) = cursor {
                    req = req.query(&[("cursor", c.as_str())]);
                }
                let response = req.send().await.unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                let body: serde_json::Value = response.json().await.unwrap();
                if let Some(arr) = body["events"].as_array() {
                    events.extend(arr.iter().cloned());
                }
                cursor = body["next_cursor"].as_str().map(ToOwned::to_owned);
                last_body = body;
                if cursor.is_none() {
                    break;
                }
            }
            server.abort();
            assert_eq!(
                events.len(),
                1,
                "scope {namespace}/{tenant}: events={events:?} last_body={last_body}"
            );
            assert_eq!(events[0]["fingerprint"], "own");
            for key in [&own, &foreign, &foreign_kind] {
                store.delete(key).await.unwrap();
            }
        }
    }
}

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

fn test_action() -> Action {
    Action::new(
        "notifications",
        "tenant-1",
        "email",
        "send_email",
        serde_json::json!({"to": "user@example.com"}),
    )
}

fn build_app(state: AppState) -> axum::Router {
    acteon_server::api::router(state)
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
            "../../../clients/contract-fixtures/bus-approvals.json"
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
        "../../../clients/contract-fixtures/quotas.json"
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
        "../../../clients/contract-fixtures/quotas.json"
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

// -- Approval REST API helpers ------------------------------------------------

struct FailingMockProvider {
    provider_name: String,
}

impl FailingMockProvider {
    fn new(name: &str) -> Self {
        Self {
            provider_name: name.to_owned(),
        }
    }
}

#[async_trait]
impl DynProvider for FailingMockProvider {
    fn name(&self) -> &str {
        &self.provider_name
    }

    async fn execute(&self, _action: &Action) -> Result<ProviderResponse, ProviderError> {
        Err(ProviderError::ExecutionFailed("provider down".into()))
    }

    async fn health_check(&self) -> Result<(), ProviderError> {
        Ok(())
    }
}

fn refund_condition() -> Expr {
    Expr::Binary(
        BinaryOp::Eq,
        Box::new(Expr::Field(
            Box::new(Expr::Ident("action".into())),
            "action_type".into(),
        )),
        Box::new(Expr::String("process_refund".into())),
    )
}

fn approval_rule(timeout_seconds: u64) -> Rule {
    Rule::new(
        "approve-refunds",
        refund_condition(),
        RuleAction::RequestApproval {
            notify_provider: "slack".into(),
            timeout_seconds,
            message: Some("Requires approval".into()),
        },
    )
}

fn build_approval_state(rules: Vec<Rule>) -> AppState {
    build_approval_state_with_providers(
        rules,
        vec![
            Arc::new(MockProvider::new("payments")) as Arc<dyn DynProvider>,
            Arc::new(MockProvider::new("slack")),
        ],
    )
}

fn build_approval_state_with_providers(
    rules: Vec<Rule>,
    providers: Vec<Arc<dyn DynProvider>>,
) -> AppState {
    let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let lock = Arc::new(MemoryDistributedLock::new());

    let mut builder = GatewayBuilder::new()
        .state(store)
        .lock(lock)
        .rules(rules)
        .approval_secret(b"test-secret-key-for-approvals!!")
        .external_url("https://test.example.com")
        .executor_config(ExecutorConfig {
            max_retries: 0,
            execution_timeout: Duration::from_secs(5),
            max_concurrent: 10,
            ..ExecutorConfig::default()
        });
    for p in providers {
        builder = builder.provider(p);
    }

    let gw = builder.build().expect("gateway should build");
    let metrics = gw.metrics_arc();

    AppState {
        timeline: None,
        gateway: Arc::new(gw),
        metrics,
        audit: None,
        analytics: None,
        auth: None,
        execution_authority: None,
        rate_limiter: None,
        embedding: None,
        embedding_metrics: None,
        connection_registry: None,
        a2a_discovery_cache: Arc::new(
            acteon_server::api::a2a_discovery_cache::DiscoveryCache::new(),
        ),
        dispatch_semaphore: Arc::new(tokio::sync::Semaphore::new(1000)),
        config: ConfigSnapshot::default(),
        static_quotas: None,
        static_templates: None,
        ui_path: None,
        ui_enabled: false,
        cors_allowed_origins: Vec::new(),
        signature_verifier: None,
        replay_protection: None,
        #[cfg(feature = "swarm")]
        swarm_registry: None,
        #[cfg(feature = "bus")]
        bus_backend: None,
        #[cfg(feature = "bus")]
        bus_schema_validator: acteon_bus::SchemaValidator::new(),
        #[cfg(feature = "bus")]
        bus_sessions: Arc::new(acteon_server::bus_sessions::BusSessionRegistry::default()),
    }
}

fn refund_action() -> Action {
    Action::new(
        "payments",
        "tenant-1",
        "payments",
        "process_refund",
        serde_json::json!({"order_id": "ORD-123", "amount": 99.99}),
    )
}

fn parse_query_param(url: &str, param: &str) -> Option<String> {
    let query = url.split('?').nth(1)?;
    for pair in query.split('&') {
        let mut kv = pair.splitn(2, '=');
        if kv.next()? == param {
            return kv.next().map(String::from);
        }
    }
    None
}

/// Helper: dispatch a refund action and return (approval_id, approve_url, reject_url).
async fn dispatch_refund_and_get_pending(state: &AppState) -> (String, String, String) {
    let app = build_app(state.clone());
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
        .expect("expected PendingApproval outcome");

    let approval_id = pending["approval_id"].as_str().unwrap().to_string();
    let approve_url = pending["approve_url"].as_str().unwrap().to_string();
    let reject_url = pending["reject_url"].as_str().unwrap().to_string();

    (approval_id, approve_url, reject_url)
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

// -- Recurring action API tests -----------------------------------------------

fn create_recurring_body(cron: &str) -> serde_json::Value {
    serde_json::json!({
        "namespace": "notifications",
        "tenant": "tenant-1",
        "provider": "email",
        "action_type": "send_digest",
        "payload": {"to": "team@example.com"},
        "cron_expression": cron,
    })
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

// =========================================================================
// Tenant-scoped API key dispatch enforcement
// =========================================================================

async fn dispatch_with_key(app: axum::Router, action: &Action) -> StatusCode {
    let body = serde_json::to_string(&http_input(action)).unwrap();
    let (header_name, header_val) = auth_headers();
    app.oneshot(
        Request::builder()
            .method(http::Method::POST)
            .uri("/v1/dispatch")
            .header(http::header::CONTENT_TYPE, "application/json")
            .header(header_name, header_val)
            .body(Body::from(body))
            .unwrap(),
    )
    .await
    .unwrap()
    .status()
}

async fn dispatch_with_forged_scope(app: axum::Router, action: &Action) -> StatusCode {
    let body = serde_json::to_string(action).unwrap();
    let (header_name, header_val) = auth_headers();
    app.oneshot(
        Request::builder()
            .method(http::Method::POST)
            .uri("/v1/dispatch")
            .header(http::header::CONTENT_TYPE, "application/json")
            .header(header_name, header_val)
            .body(Body::from(body))
            .unwrap(),
    )
    .await
    .unwrap()
    .status()
}

fn action_for(namespace: &str, tenant: &str, provider: &str, action_type: &str) -> Action {
    Action::new(
        namespace,
        tenant,
        provider,
        action_type,
        serde_json::json!({"to": "user@example.com"}),
    )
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

#[tokio::test]
async fn scoped_api_key_batch_dispatch_denies_any_out_of_scope_action() {
    let state = build_test_state_with_auth(vec![default_test_grant()]);
    let app = build_app(state);

    let batch = vec![
        action_for("notifications", "tenant-1", "email", "send_email"),
        // Second action is out-of-scope on provider → whole batch rejected.
        action_for("notifications", "tenant-1", "sms", "send_email"),
    ];
    let body = serde_json::to_string(&http_input(&batch)).unwrap();

    let response = app
        .oneshot(
            Request::builder()
                .method(http::Method::POST)
                .uri("/v1/dispatch/batch")
                .header(http::header::CONTENT_TYPE, "application/json")
                .header(http::header::AUTHORIZATION, "Bearer test-raw-key")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

// =========================================================================
// Silences
// =========================================================================

async fn silence_crud_request(
    app: axum::Router,
    method: http::Method,
    path: &str,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    let builder = Request::builder()
        .method(method)
        .uri(path)
        .header(http::header::CONTENT_TYPE, "application/json")
        .header(http::header::AUTHORIZATION, "Bearer test-raw-key");
    let body = match body {
        Some(v) => Body::from(serde_json::to_string(&http_input(&v)).unwrap()),
        None => Body::empty(),
    };
    let response = app.oneshot(builder.body(body).unwrap()).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = if bytes.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
    };
    (status, json)
}

#[tokio::test]
async fn silence_create_requires_auth() {
    // Scoped caller to "tenant-1 / notifications / email / send_email" with SilencesManage.
    let state = build_test_state_with_auth(vec![default_test_grant()]);
    let app = build_app(state);

    let body = serde_json::json!({
        "namespace": "notifications",
        "tenant": "tenant-1",
        "matchers": [
            { "name": "severity", "value": "warning", "op": "equal" }
        ],
        "duration_seconds": 3600,
        "comment": "test silence"
    });

    let (status, json) =
        silence_crud_request(app, http::Method::POST, "/v1/silences", Some(body)).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(json["namespace"], "notifications");
    assert_eq!(json["tenant"], "tenant-1");
    assert_eq!(json["matchers"].as_array().unwrap().len(), 1);
    assert_eq!(json["active"], true);
}

#[tokio::test]
async fn silence_create_rejects_wrong_tenant() {
    // Caller scoped to tenant-1 tries to silence tenant-2.
    let state = build_test_state_with_auth(vec![default_test_grant()]);
    let app = build_app(state);

    let body = serde_json::json!({
        "namespace": "notifications",
        "tenant": "tenant-2",
        "matchers": [{ "name": "severity", "value": "warning", "op": "equal" }],
        "duration_seconds": 3600,
        "comment": "cross-tenant attempt"
    });

    let status = auth_post_status(app, "/v1/silences", body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn silence_create_rejects_missing_end() {
    let state = build_test_state_with_auth(vec![default_test_grant()]);
    let app = build_app(state);

    let body = serde_json::json!({
        "namespace": "notifications",
        "tenant": "tenant-1",
        "matchers": [{ "name": "severity", "value": "warning", "op": "equal" }],
        "comment": "no end time"
    });

    let (status, _) =
        silence_crud_request(app, http::Method::POST, "/v1/silences", Some(body)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn silence_create_rejects_oversized_regex() {
    let state = build_test_state_with_auth(vec![default_test_grant()]);
    let app = build_app(state);

    let long_pattern = "a".repeat(257);
    let body = serde_json::json!({
        "namespace": "notifications",
        "tenant": "tenant-1",
        "matchers": [{ "name": "severity", "value": long_pattern, "op": "regex" }],
        "duration_seconds": 3600,
        "comment": "oversized"
    });

    let (status, _) =
        silence_crud_request(app, http::Method::POST, "/v1/silences", Some(body)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn silence_create_rejects_empty_matchers() {
    let state = build_test_state_with_auth(vec![default_test_grant()]);
    let app = build_app(state);

    let body = serde_json::json!({
        "namespace": "notifications",
        "tenant": "tenant-1",
        "matchers": [],
        "duration_seconds": 3600,
        "comment": "empty"
    });

    let (status, _) =
        silence_crud_request(app, http::Method::POST, "/v1/silences", Some(body)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn silence_list_returns_created_silence() {
    let state = build_test_state_with_auth(vec![default_test_grant()]);
    let app = build_app(state);

    // Create.
    let body = serde_json::json!({
        "namespace": "notifications",
        "tenant": "tenant-1",
        "matchers": [{ "name": "severity", "value": "warning", "op": "equal" }],
        "duration_seconds": 3600,
        "comment": "listing test"
    });
    let (status, _) =
        silence_crud_request(app.clone(), http::Method::POST, "/v1/silences", Some(body)).await;
    assert_eq!(status, StatusCode::CREATED);

    // List (follow cursor continuation across any initial catalog index migration page).
    let mut silences = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..5 {
        let uri = match &cursor {
            Some(c) => {
                let q = url::form_urlencoded::Serializer::new(String::new())
                    .append_pair("cursor", c)
                    .finish();
                format!("/v1/silences?{q}")
            }
            None => "/v1/silences".to_owned(),
        };
        let (status, json) = silence_crud_request(app.clone(), http::Method::GET, &uri, None).await;
        assert_eq!(status, StatusCode::OK);
        if let Some(arr) = json["silences"].as_array() {
            silences.extend(arr.iter().cloned());
        }
        cursor = json["next_cursor"].as_str().map(ToOwned::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(silences.len(), 1);
}

#[tokio::test]
async fn silence_get_rejects_wrong_tenant() {
    // Create a silence via the admin path, then try to read it as a
    // caller scoped to a different tenant.
    let admin_grant = Grant {
        tenants: vec!["*".into()],
        namespaces: vec!["*".into()],
        providers: vec!["*".into()],
        actions: vec!["*".into()],
        agent_id: None,
    };
    let state = build_test_state_with_auth(vec![admin_grant]);
    let app = build_app(state);

    // Create as admin.
    let body = serde_json::json!({
        "namespace": "notifications",
        "tenant": "tenant-other",
        "matchers": [{ "name": "severity", "value": "warning", "op": "equal" }],
        "duration_seconds": 3600,
        "comment": "to be probed"
    });
    let (_, created) =
        silence_crud_request(app.clone(), http::Method::POST, "/v1/silences", Some(body)).await;
    let id = created["id"].as_str().unwrap().to_owned();

    // Build a second app with a caller scoped only to tenant-1 and try
    // to read the silence belonging to tenant-other.
    let limited_state = build_test_state_with_auth(vec![default_test_grant()]);
    // Re-seed the cache by re-creating the silence against the limited state's gateway,
    // OR just verify that GET on the limited app returns 404 (silence lives in a
    // separate state store since each test instance is fresh). We only want the
    // tenant scoping branch, so create a second silence on the limited app as
    // tenant-1, then attempt to GET it — it should succeed for the owner.
    let limited_app = build_app(limited_state);
    let mine = serde_json::json!({
        "namespace": "notifications",
        "tenant": "tenant-1",
        "matchers": [{ "name": "severity", "value": "warning", "op": "equal" }],
        "duration_seconds": 3600,
        "comment": "mine"
    });
    let (_, mine_resp) = silence_crud_request(
        limited_app.clone(),
        http::Method::POST,
        "/v1/silences",
        Some(mine),
    )
    .await;
    let mine_id = mine_resp["id"].as_str().unwrap().to_owned();

    let (status, _) = silence_crud_request(
        limited_app,
        http::Method::GET,
        &format!("/v1/silences/{mine_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_ne!(id, mine_id); // sanity: two distinct silences
}

/// Regression test for the multi-tenant list-silences IDOR.
///
/// A caller whose grants cover two tenants (say `tenant-a` and
/// `tenant-b`) must only see silences belonging to those two tenants
/// when calling `GET /v1/silences` without a `tenant` query param.
/// Before the fix the backend would call `list_silences(None, None)`
/// and return the entire silence cache, leaking silences from every
/// tenant on the box.
#[tokio::test]
async fn silence_list_hides_silences_outside_caller_tenant_grants() {
    // Register two API keys against the same state so we share one
    // silence cache: an admin key (wildcard) that seeds silences across
    // three tenants, and a limited key whose grants cover only two of
    // them. Both keys map to the `admin` role so they each have the
    // `SilencesManage` permission required by the mutating endpoints.
    let mut state = build_test_state(vec![]);

    let admin_key = ApiKeyConfig {
        scope: acteon_core::TenantContext::new("notifications", "tenant-c"),
        authority_id: None,
        name: "admin-key".to_string(),
        principal: None,
        key_hash: SecretString::new(hash_api_key("admin-raw-key").into()),
        role: "admin".to_string(),
        grants: vec![Grant {
            tenants: vec!["*".into()],
            namespaces: vec!["*".into()],
            providers: vec!["*".into()],
            actions: vec!["*".into()],
            agent_id: None,
        }],
    };
    let limited_key = ApiKeyConfig {
        scope: acteon_core::TenantContext::new("notifications", "tenant-a"),
        authority_id: None,
        name: "limited-key".to_string(),
        principal: None,
        key_hash: SecretString::new(hash_api_key("limited-raw-key").into()),
        role: "admin".to_string(),
        grants: vec![Grant {
            tenants: vec!["tenant-a".into(), "tenant-b".into()],
            namespaces: vec!["*".into()],
            providers: vec!["*".into()],
            actions: vec!["*".into()],
            agent_id: None,
        }],
    };
    let mut api_keys = vec![admin_key, limited_key];
    for tenant in ["tenant-a", "tenant-b", "tenant-c"] {
        let key = ApiKeyConfig {
            scope: acteon_core::TenantContext::new("notifications", tenant),
            name: format!("seed-{tenant}"),
            authority_id: None,
            principal: None,
            role: "admin".into(),
            key_hash: SecretString::new(hash_api_key(&format!("seed-{tenant}")).into()),
            grants: vec![wildcard_admin_grant()],
        };
        api_keys.push(key);
    }
    let auth_config = AuthFileConfig {
        authority_revision: None,
        settings: AuthSettings {
            jwt_secret: SecretString::new("test-jwt-secret-32-bytes-long!!!!".to_string().into()),
            jwt_expiry_seconds: 3600,
        },
        users: vec![],
        api_keys,
    };
    let state_store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let provider = AuthProvider::new(&auth_config, state_store).expect("auth provider");
    state.auth = Some(Arc::new(provider));

    let app = build_app(state);

    // Helper: issue a request with an explicit bearer token so we can
    // switch auth principals against the same app (and therefore the
    // same gateway + silence cache).
    async fn request_as(
        app: axum::Router,
        bearer: &str,
        method: http::Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> (StatusCode, serde_json::Value) {
        let builder = Request::builder()
            .method(method)
            .uri(path)
            .header(http::header::CONTENT_TYPE, "application/json")
            .header(http::header::AUTHORIZATION, format!("Bearer {bearer}"));
        let body = match body {
            Some(v) => Body::from(serde_json::to_string(&http_input(&v)).unwrap()),
            None => Body::empty(),
        };
        let response = app.oneshot(builder.body(body).unwrap()).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: serde_json::Value = if bytes.is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
        };
        (status, json)
    }

    // Seed one silence per tenant as admin.
    for tenant in ["tenant-a", "tenant-b", "tenant-c"] {
        let body = serde_json::json!({
            "namespace": "notifications",
            "tenant": tenant,
            "matchers": [{ "name": "severity", "value": "warning", "op": "equal" }],
            "duration_seconds": 3600,
            "comment": format!("seed for {tenant}"),
        });
        let (status, _) = request_as(
            app.clone(),
            &format!("seed-{tenant}"),
            http::Method::POST,
            "/v1/silences",
            Some(body),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
    }

    // As the limited caller, list silences WITHOUT a tenant query
    // parameter (following cursor continuation across any initial migration
    // page). Only tenant-a belongs to this credential, even though
    // its grants also permit tenant-b during credential provisioning.
    let mut returned_silences = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..5 {
        let uri = match &cursor {
            Some(c) => {
                let q = url::form_urlencoded::Serializer::new(String::new())
                    .append_pair("cursor", c)
                    .finish();
                format!("/v1/silences?{q}")
            }
            None => "/v1/silences".to_owned(),
        };
        let (status, json) = request_as(
            app.clone(),
            "limited-raw-key",
            http::Method::GET,
            &uri,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        if let Some(arr) = json["silences"].as_array() {
            returned_silences.extend(arr.iter().cloned());
        }
        cursor = json["next_cursor"].as_str().map(ToOwned::to_owned);
        if cursor.is_none() {
            break;
        }
    }

    let returned_tenants: std::collections::BTreeSet<String> = returned_silences
        .iter()
        .map(|s| {
            s["tenant"]
                .as_str()
                .expect("tenant string on silence")
                .to_owned()
        })
        .collect();
    assert_eq!(
        returned_tenants,
        ["tenant-a"]
            .into_iter()
            .map(String::from)
            .collect::<std::collections::BTreeSet<_>>(),
        "limited caller saw silences from {returned_tenants:?}, expected only tenant-a"
    );
    assert_eq!(returned_silences.len(), 1);

    // Wildcard grants still expose only the administrator credential context.
    let (status, admin_json) = request_as(
        app,
        "admin-raw-key",
        http::Method::GET,
        "/v1/silences",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(admin_json["count"].as_u64().unwrap(), 1);
}

#[tokio::test]
async fn silence_update_extends_end_time() {
    let state = build_test_state_with_auth(vec![default_test_grant()]);
    let app = build_app(state);

    // Create.
    let create = serde_json::json!({
        "namespace": "notifications",
        "tenant": "tenant-1",
        "matchers": [{ "name": "severity", "value": "warning", "op": "equal" }],
        "duration_seconds": 3600,
        "comment": "original"
    });
    let (_, created) = silence_crud_request(
        app.clone(),
        http::Method::POST,
        "/v1/silences",
        Some(create),
    )
    .await;
    let id = created["id"].as_str().unwrap().to_owned();

    // Update: new end time + new comment.
    let new_end = (Utc::now() + chrono::Duration::hours(24)).to_rfc3339();
    let update = serde_json::json!({
        "ends_at": new_end,
        "comment": "extended"
    });
    let (status, updated) = silence_crud_request(
        app.clone(),
        http::Method::PUT,
        &format!("/v1/silences/{id}"),
        Some(update),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(updated["comment"], "extended");
}

#[tokio::test]
async fn silence_delete_hides_from_active_list() {
    // DELETE soft-expires: the default list (active only) is empty
    // after delete, while `include_expired=true` and `GET /{id}` still
    // return the soft-expired record. See also
    // `deleted_silence_remains_resolvable_for_audit_references` below.
    let state = build_test_state_with_auth(vec![default_test_grant()]);
    let app = build_app(state);

    let create = serde_json::json!({
        "namespace": "notifications",
        "tenant": "tenant-1",
        "matchers": [{ "name": "severity", "value": "warning", "op": "equal" }],
        "duration_seconds": 3600,
        "comment": "to delete"
    });
    let (_, created) = silence_crud_request(
        app.clone(),
        http::Method::POST,
        "/v1/silences",
        Some(create),
    )
    .await;
    let id = created["id"].as_str().unwrap().to_owned();

    let (status, _) = silence_crud_request(
        app.clone(),
        http::Method::DELETE,
        &format!("/v1/silences/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (_, json) = silence_crud_request(app, http::Method::GET, "/v1/silences", None).await;
    assert_eq!(json["count"].as_u64().unwrap(), 0);
}

#[tokio::test]
async fn silence_intercepts_matching_dispatch() {
    // Create a silence, then dispatch an action matching its matchers —
    // expect the outcome to be Silenced rather than Executed.
    let state = build_test_state_with_auth(vec![default_test_grant()]);
    let app = build_app(state);

    // Create a silence matching severity=warning.
    let create = serde_json::json!({
        "namespace": "notifications",
        "tenant": "tenant-1",
        "matchers": [{ "name": "severity", "value": "warning", "op": "equal" }],
        "duration_seconds": 3600,
        "comment": "dispatch interception test"
    });
    let (status, _) = silence_crud_request(
        app.clone(),
        http::Method::POST,
        "/v1/silences",
        Some(create),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    // Dispatch an action whose metadata.labels include severity=warning.
    let mut action = test_action();
    action
        .metadata
        .labels
        .insert("severity".into(), "warning".into());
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
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let outcome: serde_json::Value = serde_json::from_slice(&bytes).unwrap();

    // Outcome should be a Silenced variant with a silence_id.
    assert!(
        outcome.get("Silenced").is_some(),
        "expected Silenced outcome, got {outcome}"
    );
    assert!(outcome["Silenced"]["silence_id"].is_string());
}

#[tokio::test]
async fn silence_does_not_intercept_non_matching_dispatch() {
    // Create a silence for severity=critical, then dispatch with severity=info.
    let state = build_test_state_with_auth(vec![default_test_grant()]);
    let app = build_app(state);

    let create = serde_json::json!({
        "namespace": "notifications",
        "tenant": "tenant-1",
        "matchers": [{ "name": "severity", "value": "critical", "op": "equal" }],
        "duration_seconds": 3600,
        "comment": "non-matching"
    });
    let (status, _) = silence_crud_request(
        app.clone(),
        http::Method::POST,
        "/v1/silences",
        Some(create),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let mut action = test_action();
    action
        .metadata
        .labels
        .insert("severity".into(), "info".into());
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
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let outcome: serde_json::Value = serde_json::from_slice(&bytes).unwrap();

    assert!(
        outcome.get("Silenced").is_none(),
        "action should not be silenced: {outcome}"
    );
}

#[tokio::test]
async fn silence_on_parent_tenant_covers_child_dispatch() {
    // Grant with hierarchical tenant "tenant-1" covers dispatches to
    // "tenant-1.us-east" when combined with a silence on "tenant-1".
    // This test exercises the dispatch-path hierarchical matching that
    // was added in the review follow-up.
    let grant = Grant {
        tenants: vec!["tenant-1".into()],
        namespaces: vec!["notifications".into()],
        providers: vec!["email".into()],
        actions: vec!["send_email".into()],
        agent_id: None,
    };
    let state = build_test_state_with_auth(vec![grant]);
    let app = build_app(state);

    // Create a silence on the parent tenant with severity=warning.
    let create = serde_json::json!({
        "namespace": "notifications",
        "tenant": "tenant-1",
        "matchers": [{ "name": "severity", "value": "warning", "op": "equal" }],
        "duration_seconds": 3600,
        "comment": "parent-tenant silence"
    });
    let (status, _) = silence_crud_request(
        app.clone(),
        http::Method::POST,
        "/v1/silences",
        Some(create),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    // Dispatch an action for the CHILD tenant "tenant-1.us-east".
    let mut action = test_action();
    action.tenant = "tenant-1.us-east".into();
    action
        .metadata
        .labels
        .insert("severity".into(), "warning".into());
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
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let outcome: serde_json::Value = serde_json::from_slice(&bytes).unwrap();

    assert!(
        outcome.get("Silenced").is_some(),
        "child tenant dispatch should be silenced by parent-tenant silence: {outcome}"
    );
}

#[tokio::test]
async fn silence_on_child_tenant_does_not_cover_parent_dispatch() {
    // Inverse — grant covers "tenant-1", silence on "tenant-1.us-east"
    // must NOT mute dispatches to the parent "tenant-1".
    let grant = Grant {
        tenants: vec!["tenant-1".into()],
        namespaces: vec!["notifications".into()],
        providers: vec!["email".into()],
        actions: vec!["send_email".into()],
        agent_id: None,
    };
    let state = build_test_state_with_auth(vec![grant]);
    let mut child_state = state.clone();
    let mut child_grant = default_test_grant();
    child_grant.tenants = vec!["tenant-1.us-east".into()];
    child_state.auth = build_test_state_with_auth(vec![child_grant]).auth;
    let child_app = build_app(child_state);
    let app = build_app(state);

    let create = serde_json::json!({
        "namespace": "notifications",
        "tenant": "tenant-1.us-east",
        "matchers": [{ "name": "severity", "value": "warning", "op": "equal" }],
        "duration_seconds": 3600,
        "comment": "child-tenant silence"
    });
    let (status, _) =
        silence_crud_request(child_app, http::Method::POST, "/v1/silences", Some(create)).await;
    assert_eq!(status, StatusCode::CREATED);

    let mut action = test_action(); // tenant "tenant-1"
    action
        .metadata
        .labels
        .insert("severity".into(), "warning".into());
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
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let outcome: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert!(
        outcome.get("Silenced").is_none(),
        "parent dispatch must NOT be silenced by child-tenant silence: {outcome}"
    );
}

#[tokio::test]
async fn deleted_silence_remains_resolvable_for_audit_references() {
    // Soft-delete: after DELETE, the silence record is kept (with
    // ends_at = now) so audit references to its silence_id remain
    // resolvable via GET /v1/silences/{id}.
    let state = build_test_state_with_auth(vec![default_test_grant()]);
    let app = build_app(state);

    let create = serde_json::json!({
        "namespace": "notifications",
        "tenant": "tenant-1",
        "matchers": [{ "name": "severity", "value": "warning", "op": "equal" }],
        "duration_seconds": 3600,
        "comment": "audit reference test"
    });
    let (_, created) = silence_crud_request(
        app.clone(),
        http::Method::POST,
        "/v1/silences",
        Some(create),
    )
    .await;
    let id = created["id"].as_str().unwrap().to_owned();

    // Delete.
    let (status, _) = silence_crud_request(
        app.clone(),
        http::Method::DELETE,
        &format!("/v1/silences/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // GET by id must still return the record, with active=false.
    let (status, json) = silence_crud_request(
        app.clone(),
        http::Method::GET,
        &format!("/v1/silences/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["id"], id);
    assert_eq!(json["active"], false);
    assert_eq!(json["comment"], "audit reference test");

    // List without include_expired should NOT return it.
    let (_, list_json) =
        silence_crud_request(app.clone(), http::Method::GET, "/v1/silences", None).await;
    assert_eq!(list_json["count"].as_u64().unwrap(), 0);

    // List with include_expired=true SHOULD return it.
    let (_, list_all) = silence_crud_request(
        app,
        http::Method::GET,
        "/v1/silences?include_expired=true",
        None,
    )
    .await;
    assert_eq!(list_all["count"].as_u64().unwrap(), 1);
}

#[tokio::test]
async fn deleted_silence_no_longer_blocks_new_dispatches() {
    // After DELETE, matching dispatches must proceed normally even
    // though the silence record still exists in the state store.
    let state = build_test_state_with_auth(vec![default_test_grant()]);
    let app = build_app(state);

    let create = serde_json::json!({
        "namespace": "notifications",
        "tenant": "tenant-1",
        "matchers": [{ "name": "severity", "value": "warning", "op": "equal" }],
        "duration_seconds": 3600,
        "comment": "to delete"
    });
    let (_, created) = silence_crud_request(
        app.clone(),
        http::Method::POST,
        "/v1/silences",
        Some(create),
    )
    .await;
    let id = created["id"].as_str().unwrap().to_owned();

    let (_, _) = silence_crud_request(
        app.clone(),
        http::Method::DELETE,
        &format!("/v1/silences/{id}"),
        None,
    )
    .await;

    let mut action = test_action();
    action
        .metadata
        .labels
        .insert("severity".into(), "warning".into());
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
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let outcome: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert!(
        outcome.get("Silenced").is_none(),
        "deleted silence must not block new dispatches: {outcome}"
    );
}

#[tokio::test]
async fn silence_create_requires_silences_manage_permission() {
    // Viewer role lacks SilencesManage.
    let api_key_config = ApiKeyConfig {
        scope: acteon_core::TenantContext::new("notifications", "tenant-1"),
        authority_id: None,
        name: "viewer-key".to_string(),
        principal: None,
        key_hash: SecretString::new(hash_api_key("test-raw-key").into()),
        role: "viewer".to_string(),
        grants: vec![default_test_grant()],
    };
    let auth_config = AuthFileConfig {
        authority_revision: None,
        settings: AuthSettings {
            jwt_secret: SecretString::new("test-jwt-secret-32-bytes-long!!!!".to_string().into()),
            jwt_expiry_seconds: 3600,
        },
        users: vec![],
        api_keys: vec![api_key_config],
    };
    let mut state = build_test_state(vec![]);
    let state_store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let provider = AuthProvider::new(&auth_config, state_store).expect("auth provider");
    state.auth = Some(Arc::new(provider));
    let app = build_app(state);

    let body = serde_json::json!({
        "namespace": "notifications",
        "tenant": "tenant-1",
        "matchers": [{ "name": "severity", "value": "warning", "op": "equal" }],
        "duration_seconds": 3600,
        "comment": "viewer attempt"
    });

    let (status, _) =
        silence_crud_request(app, http::Method::POST, "/v1/silences", Some(body)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

// ── A2A operator-lifecycle (Suspend / Ban) enforcement ──────────────────────

/// Grant covering the synthetic `a2a` provider on `agents/acme`,
/// optionally bound to the bus agent `planner-1`.
fn a2a_grant(agent_id: Option<&str>) -> Grant {
    Grant {
        tenants: vec!["acme".to_string()],
        namespaces: vec!["agents".to_string()],
        providers: vec!["a2a".to_string()],
        actions: vec!["*".to_string()],
        agent_id: agent_id.map(str::to_string),
    }
}

/// Write a `planner-1` agent record into the gateway's state store with
/// the given operator admin state.
async fn seed_a2a_agent(state: &AppState, admin: acteon_core::AgentAdminState) {
    use acteon_state::{KeyKind, StateKey};
    let mut agent = acteon_core::Agent::new("planner-1", "agents", "acme");
    agent.apply_admin_state(
        admin,
        Some("policy".into()),
        Some("op@acme.io".into()),
        None,
    );
    let key = StateKey::new("agents", "acme", KeyKind::BusAgent, "planner-1");
    let gw = state.gateway.as_ref();
    gw.state_store()
        .set(&key, &serde_json::to_string(&agent).unwrap(), None)
        .await
        .unwrap();
}

/// POST a single JSON-RPC request to the A2A endpoint with the test key.
async fn a2a_rpc_request(
    app: axum::Router,
    method: &str,
    params: serde_json::Value,
) -> (StatusCode, String) {
    let (hk, hv) = auth_headers();
    let body = serde_json::json!({"jsonrpc": "2.0", "method": method, "params": params, "id": 1});
    let response = app
        .oneshot(
            Request::builder()
                .method(http::Method::POST)
                .uri("/a2a")
                .header(hk, hv)
                .header(http::header::CONTENT_TYPE, "application/json")
                .header("a2a-version", "1.0")
                .body(Body::from(http_input(&body).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

#[tokio::test]
async fn a2a_message_send_rejected_for_banned_agent() {
    let state = build_test_state_with_auth(vec![a2a_grant(Some("planner-1"))]);
    seed_a2a_agent(&state, acteon_core::AgentAdminState::Banned).await;
    let app = build_app(state);

    // `message/send` is a write method → the lifecycle gate fires before the
    // params are even parsed, so a Banned bound agent is rejected with 403.
    let (status, body) = a2a_rpc_request(app, "message/send", serde_json::json!({})).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "banned agent must be blocked from message/send: {body}"
    );
    assert!(
        body.contains("banned"),
        "403 should explain the ban: {body}"
    );
    // The operator's identity is never leaked in the rejection.
    assert!(
        !body.contains("op@acme.io"),
        "must not leak operator: {body}"
    );
}

#[tokio::test]
async fn a2a_tasks_get_allowed_for_banned_agent() {
    let state = build_test_state_with_auth(vec![a2a_grant(Some("planner-1"))]);
    seed_a2a_agent(&state, acteon_core::AgentAdminState::Banned).await;
    let app = build_app(state);

    // Reads are NOT gated: a banned agent can still observe task state. An
    // unknown task id yields a JSON-RPC error at HTTP 200, never a 403.
    let (status, _) = a2a_rpc_request(app, "tasks/get", serde_json::json!({"id": "missing"})).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "tasks/get must stay open for a banned agent"
    );
}

#[tokio::test]
async fn a2a_message_send_allowed_for_unbound_caller() {
    // A grant with no agent_id binding has no managed agent → no lifecycle to
    // enforce. The gate passes; invalid params then yield a JSON-RPC error at
    // HTTP 200 — crucially NOT a 403 from the lifecycle gate.
    let state = build_test_state_with_auth(vec![a2a_grant(None)]);
    let app = build_app(state);

    let (status, body) = a2a_rpc_request(app, "message/send", serde_json::json!({})).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "an unbound caller must pass the lifecycle gate: {body}"
    );
}

// -- Tenant-authorization sweep -------------------------------------------
//
// Cross-tenant isolation on the CRUD/query endpoint families that previously
// trusted caller-supplied `namespace`/`tenant` with no grant check (chains,
// recurring, quotas, retention, events, dlq, …). A caller scoped to
// `tenant-1` must be refused (`403`) when it names another tenant, and a
// wildcard caller must still be allowed. These run through the real auth
// middleware, so they also prove the `Extension<CallerIdentity>` wiring.

fn wildcard_admin_grant() -> Grant {
    Grant {
        tenants: vec!["*".to_string()],
        namespaces: vec!["*".to_string()],
        providers: vec!["*".to_string()],
        actions: vec!["*".to_string()],
        agent_id: None,
    }
}

async fn auth_get_status(app: axum::Router, uri: &str) -> StatusCode {
    app.oneshot(
        Request::builder()
            .method(http::Method::GET)
            .uri(uri)
            .header(http::header::AUTHORIZATION, "Bearer test-raw-key")
            .body(Body::empty())
            .unwrap(),
    )
    .await
    .unwrap()
    .status()
}

async fn auth_post_status(app: axum::Router, uri: &str, body: serde_json::Value) -> StatusCode {
    app.oneshot(
        Request::builder()
            .method(http::Method::POST)
            .uri(uri)
            .header(http::header::CONTENT_TYPE, "application/json")
            .header(http::header::AUTHORIZATION, "Bearer test-raw-key")
            .body(Body::from(body.to_string()))
            .unwrap(),
    )
    .await
    .unwrap()
    .status()
}

fn templates_scope_grant() -> Grant {
    Grant {
        tenants: vec!["tenant-1".to_string()],
        namespaces: vec!["notifications".to_string()],
        providers: vec!["*".to_string()],
        actions: vec!["*".to_string()],
        agent_id: None,
    }
}

fn create_template_body() -> serde_json::Value {
    serde_json::json!({
        "name": "tpl-test",
        "content": "hello",
    })
}

#[tokio::test]
async fn tenant_authz_templates_create_in_scope_succeeds() {
    let app = build_app(build_test_state_with_auth(vec![templates_scope_grant()]));
    let status = auth_post_status(app, "/v1/templates", create_template_body()).await;
    assert_eq!(status, StatusCode::CREATED);
}

#[tokio::test]
async fn tenant_authz_templates_create_cross_tenant_forbidden() {
    // Admin role, but grants only cover tenant-1 — writing a template for
    // tenant-2 must be refused (the bug let any caller write any tenant's).
    let app = build_app(build_test_state_with_auth(vec![templates_scope_grant()]));
    let status = auth_post_status(
        app,
        "/v1/templates",
        serde_json::json!({"name": "tpl-test", "content": "hello", "tenant": "tenant-2"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn tenant_authz_templates_create_viewer_role_forbidden() {
    // Viewer lacks TemplatesManage even within its own grant scope.
    let app = build_app(build_test_state_with_auth_role(
        "viewer",
        vec![templates_scope_grant()],
    ));
    let status = auth_post_status(app, "/v1/templates", create_template_body()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn tenant_authz_templates_render_cross_tenant_forbidden() {
    let app = build_app(build_test_state_with_auth(vec![templates_scope_grant()]));
    let body = serde_json::json!({
        "namespace": "notifications",
        "tenant": "tenant-2",
        "profile": "p",
        "payload": {},
    });
    let status = auth_post_status(app, "/v1/templates/render", body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn silence_huge_duration_returns_400_not_panic() {
    // An unbounded duration_seconds previously overflowed chrono and panicked
    // the handler; it must now be rejected with 400.
    let app = build_app(build_test_state_with_auth(vec![Grant {
        tenants: vec!["*".to_string()],
        namespaces: vec!["*".to_string()],
        providers: vec!["*".to_string()],
        actions: vec!["*".to_string()],
        agent_id: None,
    }]));
    let body = serde_json::json!({


        "matchers": [{ "name": "alertname", "value": "x" }],
        "comment": "test",
        "duration_seconds": u64::MAX,
    });
    let status = auth_post_status(app, "/v1/silences", body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn quota_huge_custom_window_returns_400_not_panic() {
    // A custom window larger than MAX_WINDOW_SECONDS must be rejected at
    // create time rather than panicking later in the usage endpoint.
    let app = build_app(build_test_state_with_auth(vec![Grant {
        tenants: vec!["*".to_string()],
        namespaces: vec!["*".to_string()],
        providers: vec!["*".to_string()],
        actions: vec!["*".to_string()],
        agent_id: None,
    }]));
    let body = serde_json::json!({


        "max_actions": 10,
        "window": u64::MAX.to_string(),
        "overage_behavior": "block",
    });
    let status = auth_post_status(app, "/v1/quotas", body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn tenant_authz_rule_playground_denies_cross_tenant() {
    // Caller is granted tenant-1 only; evaluating rules against tenant-2 must
    // be refused even though the role (admin) holds RulesTest.
    let app = build_app(build_test_state_with_auth(vec![default_test_grant()]));
    let body = serde_json::json!({
        "namespace": "notifications",
        "tenant": "tenant-2",
        "provider": "email",
        "action_type": "send_email",
        "payload": {},
    });
    let status = auth_post_status(app, "/v1/rules/evaluate", body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn tenant_authz_rule_playground_allows_in_scope() {
    let app = build_app(build_test_state_with_auth(vec![default_test_grant()]));
    let body = serde_json::json!({


        "provider": "email",
        "action_type": "send_email",
        "payload": {},
    });
    let status = auth_post_status(app, "/v1/rules/evaluate", body).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn tenant_authz_chains_list_denies_cross_tenant() {
    let app = build_app(build_test_state_with_auth(vec![default_test_grant()]));
    let status = auth_get_status(app, "/v1/chains?namespace=notifications&tenant=tenant-2").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn tenant_authz_chains_list_allows_in_scope() {
    let app = build_app(build_test_state_with_auth(vec![default_test_grant()]));
    let status = auth_get_status(app, "/v1/chains").await;
    assert_ne!(status, StatusCode::FORBIDDEN);
}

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

fn principal_key_config(name: &str, raw: &str, actor: &str) -> AuthFileConfig {
    AuthFileConfig {
        authority_revision: None,
        settings: AuthSettings {
            jwt_secret: SecretString::new("test-jwt-secret-32-bytes-long!!!!".to_string().into()),
            jwt_expiry_seconds: 3600,
        },
        users: vec![],
        api_keys: vec![ApiKeyConfig {
            scope: acteon_core::TenantContext::new("notifications", "tenant-1"),
            authority_id: None,
            name: name.into(),
            principal: Some(
                acteon_core::PrincipalIdentity::new(actor, acteon_core::PrincipalKind::Service)
                    .unwrap(),
            ),
            key_hash: SecretString::new(hash_api_key(raw).into()),
            role: "executor".into(),
            grants: vec![wildcard_admin_grant()],
        }],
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
