mod event_pagination;
mod hardening_pagination;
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

mod dlq_recovery;
mod quota_pagination;
mod retention_consistency;
mod schedule_consistency;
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

mod admin_and_security;
mod approvals_and_groups;
mod chains_and_events;
mod dispatch_and_rules;
mod policies_and_audit;
