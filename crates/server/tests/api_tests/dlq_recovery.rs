use super::{build_app, build_test_state, http_input};
use acteon_core::{Action, ProviderResponse, TemplateProfile, TemplateProfileField, TenantContext};
use acteon_executor::{DeadLetterSelection, ExecutorConfig};
use acteon_gateway::GatewayBuilder;
use acteon_provider::{DynProvider, ProviderError};
use acteon_server::{
    api::AppState,
    auth::{
        AuthProvider,
        api_key::hash_api_key,
        config::{ApiKeyConfig, AuthFileConfig, AuthSettings, Grant},
        crypto::SecretString,
    },
};
use acteon_state::{
    KeyKind, StateStore,
    testing::faults::{FaultStore, FaultTiming, WriteOperation},
};
use acteon_state_memory::{MemoryDistributedLock, MemoryStateStore};
use async_trait::async_trait;
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::Notify;
use tower::ServiceExt;

struct Provider {
    fail: AtomicBool,
    block: AtomicBool,
    calls: AtomicUsize,
    seen: Mutex<Vec<Action>>,
    entered: Notify,
    lose_result_response: Mutex<Option<Arc<FaultStore>>>,
}
impl Provider {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            fail: AtomicBool::new(true),
            block: AtomicBool::new(false),
            calls: AtomicUsize::new(0),
            seen: Mutex::new(Vec::new()),
            entered: Notify::new(),
            lose_result_response: Mutex::new(None),
        })
    }
}
#[async_trait]
impl DynProvider for Provider {
    fn name(&self) -> &str {
        "email"
    }
    async fn execute(&self, action: &Action) -> Result<ProviderResponse, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen.lock().unwrap().push(action.clone());
        self.entered.notify_one();
        if self.block.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        if self.fail.load(Ordering::SeqCst) {
            Err(ProviderError::Connection("injected failure".into()))
        } else {
            if let Some(store) = self.lose_result_response.lock().unwrap().take() {
                store
                    .fail_next(
                        KeyKind::Custom("dead_letter_v2".into()),
                        WriteOperation::ConditionalBatch,
                        FaultTiming::After,
                    )
                    .unwrap();
            }
            Ok(ProviderResponse::success(json!({"sent":true})))
        }
    }
    async fn health_check(&self) -> Result<(), ProviderError> {
        Ok(())
    }
}

fn auth() -> Arc<AuthProvider> {
    let api_keys = [
        ("alice", "operator", "tenant-1", "*"),
        ("bob", "operator", "tenant-1", "*"),
        ("foreign", "operator", "tenant-2", "*"),
        ("viewer", "viewer", "tenant-1", "*"),
        ("executor", "executor", "tenant-1", "*"),
        ("denied", "operator", "tenant-1", "sms"),
    ]
    .into_iter()
    .map(|(name, role, tenant, provider)| ApiKeyConfig {
        scope: TenantContext::new("notifications", tenant),
        authority_id: None,
        name: name.into(),
        principal: None,
        key_hash: SecretString::new(hash_api_key(name).into()),
        role: role.into(),
        grants: vec![Grant {
            tenants: vec!["*".into()],
            namespaces: vec!["*".into()],
            providers: vec![provider.into()],
            actions: vec!["*".into()],
            agent_id: None,
        }],
    })
    .collect();
    Arc::new(
        AuthProvider::new(
            &AuthFileConfig {
                authority_revision: None,
                settings: AuthSettings {
                    jwt_secret: SecretString::new("dlq-test-jwt-secret-32-bytes-long!".into()),
                    jwt_expiry_seconds: 3600,
                },
                users: vec![],
                api_keys,
            },
            Arc::new(MemoryStateStore::new()),
        )
        .unwrap(),
    )
}

fn state(store: Arc<dyn StateStore>, provider: Arc<Provider>) -> AppState {
    let mut state = build_test_state(vec![]);
    let gateway = Arc::new(
        GatewayBuilder::new()
            .state(store)
            .lock(Arc::new(MemoryDistributedLock::new()))
            .provider(provider)
            .dlq_enabled(true)
            .executor_config(ExecutorConfig {
                max_retries: 0,
                execution_timeout: Duration::from_secs(30),
                ..Default::default()
            })
            .build()
            .unwrap(),
    );
    state.metrics = gateway.metrics_arc();
    state.gateway = gateway;
    state.auth = Some(auth());
    state
}

async fn call(
    app: Router,
    method: &str,
    path: &str,
    credential: &str,
    body: Value,
) -> (StatusCode, Value) {
    let response = app
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("authorization", format!("Bearer {credential}"))
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    (
        status,
        if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        },
    )
}
fn action() -> Action {
    Action::new(
        "notifications",
        "tenant-1",
        "email",
        "send",
        json!({"value":"original"}),
    )
}
async fn failure(app: Router) -> (String, Action) {
    let action = action();
    let (status, result) = call(
        app.clone(),
        "POST",
        "/v1/dispatch",
        "alice",
        http_input(&action),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let (status, page) = call(app, "GET", "/v1/dlq/entries", "alice", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["entries"].as_array().unwrap().len(), 1, "{page}");
    (page["entries"][0]["id"].as_str().unwrap().into(), action)
}
async fn claim(app: Router, id: &str, owner: &str) -> Value {
    let (status, result) = call(
        app,
        "POST",
        &format!("/v1/dlq/entries/{id}/claim"),
        owner,
        json!({"request_id":uuid::Uuid::new_v4().to_string()}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    result
}

#[tokio::test]
async fn restart_inspection_claim_and_replay_preserve_identity_and_recorded_result() {
    let store = Arc::new(MemoryStateStore::new());
    let provider = Provider::new();
    let app = build_app(state(store.clone(), provider.clone()));
    let (id, original) = failure(app.clone()).await;
    assert_eq!(
        call(app.clone(), "POST", "/v1/dlq/drain", "alice", json!({}))
            .await
            .0,
        StatusCode::GONE
    );
    let restarted = build_app(state(store, provider.clone()));
    let (_, detail) = call(
        restarted.clone(),
        "GET",
        &format!("/v1/dlq/entries/{id}"),
        "alice",
        Value::Null,
    )
    .await;
    assert_eq!(detail["action"]["id"], original.id.to_string());
    assert_eq!(detail["action"]["payload"], original.payload);
    let request = json!({"request_id":uuid::Uuid::new_v4().to_string()});
    let path = format!("/v1/dlq/entries/{id}/claim");
    let (status, claimed) = call(restarted.clone(), "POST", &path, "alice", request.clone()).await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let (_, retried) = call(app, "POST", &path, "alice", request).await;
    assert_eq!(claimed["claim_token"], retried["claim_token"]);
    provider.fail.store(false, Ordering::SeqCst);
    let replay = json!({"claim_token":claimed["claim_token"]});
    for _ in 0..2 {
        let (status, result) = call(
            restarted.clone(),
            "POST",
            &format!("/v1/dlq/entries/{id}/replay"),
            "alice",
            replay.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_eq!(result["status"], "replayed");
        assert_eq!(result["timestamp"], detail["timestamp"]);
        assert_eq!(result["replay_outcome"]["http_status"], 200);
    }
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    assert!(
        provider
            .seen
            .lock()
            .unwrap()
            .iter()
            .all(|seen| seen.id == original.id)
    );
    let ack = json!({"claim_token":claimed["claim_token"],"receipt":"confirmed delivery"});
    for _ in 0..2 {
        assert_eq!(
            call(
                restarted.clone(),
                "POST",
                &format!("/v1/dlq/entries/{id}/acknowledge"),
                "alice",
                ack.clone()
            )
            .await
            .0,
            StatusCode::OK
        );
    }
    let (_, resolved) = call(
        restarted.clone(),
        "GET",
        &format!("/v1/dlq/entries/{id}"),
        "alice",
        Value::Null,
    )
    .await;
    assert_eq!(resolved["status"], "acknowledged");
    assert!(resolved["replay_outcome"].is_object());
    let (_, stats) = call(restarted, "GET", "/v1/dlq/stats", "alice", Value::Null).await;
    assert_eq!(stats["count"], 0);
}

#[tokio::test]
async fn scope_role_operation_grants_and_claim_ownership_are_enforced() {
    let provider = Provider::new();
    let app = build_app(state(Arc::new(MemoryStateStore::new()), provider.clone()));
    let (id, _) = failure(app.clone()).await;
    for credential in ["foreign", "denied"] {
        let (_, page) = call(
            app.clone(),
            "GET",
            "/v1/dlq/entries",
            credential,
            Value::Null,
        )
        .await;
        assert!(page["entries"].as_array().unwrap().is_empty());
        assert_eq!(
            call(
                app.clone(),
                "GET",
                &format!("/v1/dlq/entries/{id}"),
                credential,
                Value::Null
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
    }
    for credential in ["viewer", "executor"] {
        assert_eq!(
            call(
                app.clone(),
                "POST",
                &format!("/v1/dlq/entries/{id}/claim"),
                credential,
                json!({"request_id":uuid::Uuid::new_v4().to_string()})
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
    }
    let (_, page) = call(app.clone(), "GET", "/v1/dlq/entries", "viewer", Value::Null).await;
    assert!(page["entries"][0].get("action").is_none());
    assert!(page["entries"][0].get("claim_token").is_none());
    let claimed = claim(app.clone(), &id, "alice").await;
    for suffix in ["replay", "acknowledge", "discard"] {
        let body = match suffix {
            "replay" => json!({"claim_token":claimed["claim_token"]}),
            "acknowledge" => json!({"claim_token":claimed["claim_token"],"receipt":"stolen"}),
            _ => json!({"claim_token":claimed["claim_token"],"reason":"stolen"}),
        };
        assert_eq!(
            call(
                app.clone(),
                "POST",
                &format!("/v1/dlq/entries/{id}/{suffix}"),
                "bob",
                body
            )
            .await
            .0,
            StatusCode::CONFLICT
        );
    }
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn replay_preflight_rejection_keeps_claim_and_original_payload() {
    let provider = Provider::new();
    let mut state = state(Arc::new(MemoryStateStore::new()), provider.clone());
    let app = build_app(state.clone());
    let (id, _) = failure(app).await;
    state.replay_protection = Some((true, 3600));
    // Reserve the original ID through the same anti-replay policy as dispatch.
    let scope = DeadLetterSelection {
        scope: TenantContext::new("notifications", "tenant-1"),
        operations: vec![("*".into(), "*".into())],
    };
    let original = state
        .gateway
        .dlq_sink()
        .unwrap()
        .inspect(&scope, &id)
        .await
        .unwrap()
        .unwrap();
    state
        .gateway
        .state_store()
        .set(
            &acteon_state::StateKey::new(
                "notifications",
                "tenant-1",
                KeyKind::Custom("action_replay".into()),
                original.entry.action.id.to_string(),
            ),
            "1",
            None,
        )
        .await
        .unwrap();
    let app = build_app(state);
    let claimed = claim(app.clone(), &id, "alice").await;
    assert_eq!(
        call(
            app.clone(),
            "POST",
            &format!("/v1/dlq/entries/{id}/replay"),
            "alice",
            json!({"claim_token":claimed["claim_token"]})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let (_, record) = call(
        app,
        "GET",
        &format!("/v1/dlq/entries/{id}"),
        "alice",
        Value::Null,
    )
    .await;
    assert_eq!(record["status"], "claimed");
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn signed_template_failure_replays_original_input_without_double_rendering() {
    let provider = Provider::new();
    let mut state = state(Arc::new(MemoryStateStore::new()), provider.clone());
    let now = chrono::Utc::now();
    state.gateway.set_template_profile(TemplateProfile {
        id: "profile".into(),
        name: "profile".into(),
        namespace: "notifications".into(),
        tenant: "tenant-1".into(),
        fields: HashMap::from([(
            "value".into(),
            TemplateProfileField::Inline("{{ value }}!".into()),
        )]),
        description: None,
        created_at: now,
        updated_at: now,
        labels: HashMap::new(),
    });
    let (key, verifying) = acteon_crypto::signing::generate_keypair("test-signer");
    let mut keyring = acteon_crypto::signing::Keyring::new();
    keyring.insert(verifying);
    state.signature_verifier = Some(Arc::new(acteon_server::api::SignatureVerifier::new(
        keyring, true,
    )));
    let app = build_app(state);
    let mut original = action();
    original.template = Some("profile".into());
    original.signer_id = Some(key.signer_id().to_owned());
    original.signature = Some(key.sign(&original.canonical_bytes()));
    assert_eq!(
        call(
            app.clone(),
            "POST",
            "/v1/dispatch",
            "alice",
            http_input(&original)
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, page) = call(app.clone(), "GET", "/v1/dlq/entries", "alice", Value::Null).await;
    let id = page["entries"][0]["id"].as_str().unwrap();
    let claimed = claim(app.clone(), id, "alice").await;
    assert_eq!(claimed["entry"]["action"]["payload"], original.payload);
    provider.fail.store(false, Ordering::SeqCst);
    let (status, replayed) = call(
        app,
        "POST",
        &format!("/v1/dlq/entries/{id}/replay"),
        "alice",
        json!({"claim_token":claimed["claim_token"]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{replayed}");
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    assert!(
        provider
            .seen
            .lock()
            .unwrap()
            .iter()
            .all(|seen| seen.payload["value"] == "original!")
    );
}

#[tokio::test]
async fn interrupted_replay_is_not_resent_and_another_operator_can_reconcile_it() {
    let provider = Provider::new();
    let app = build_app(state(Arc::new(MemoryStateStore::new()), provider.clone()));
    let (id, _) = failure(app.clone()).await;
    let claimed = claim(app.clone(), &id, "alice").await;
    provider.entered.notified().await;
    provider.block.store(true, Ordering::SeqCst);
    let pending = tokio::spawn({
        let app = app.clone();
        let path = format!("/v1/dlq/entries/{id}/replay");
        let body = json!({"claim_token":claimed["claim_token"]});
        async move { call(app, "POST", &path, "alice", body).await }
    });
    tokio::time::timeout(Duration::from_secs(5), provider.entered.notified())
        .await
        .unwrap();
    pending.abort();
    assert!(pending.await.unwrap_err().is_cancelled());
    let (_, uncertain) = call(
        app.clone(),
        "GET",
        &format!("/v1/dlq/entries/{id}"),
        "bob",
        Value::Null,
    )
    .await;
    assert_eq!(uncertain["status"], "replaying");
    assert_eq!(
        call(
            app.clone(),
            "POST",
            &format!("/v1/dlq/entries/{id}/replay"),
            "alice",
            json!({"claim_token":claimed["claim_token"]})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let resolution = json!({"attempt_id":uncertain["attempt_id"],"resolution":"acknowledged","evidence":"provider confirmed outcome externally"});
    for _ in 0..2 {
        let (status, record) = call(
            app.clone(),
            "POST",
            &format!("/v1/dlq/entries/{id}/resolve"),
            "bob",
            resolution.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{record}");
        assert!(record["resolved_by"].as_str().unwrap().contains("bob"));
        assert!(record["claim_owner"].as_str().unwrap().contains("alice"));
    }
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn lost_replay_commit_response_retains_uncertainty_without_provider_execution() {
    let provider = Provider::new();
    let store = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
    let app = build_app(state(store.clone(), provider.clone()));
    let (id, _) = failure(app.clone()).await;
    let claimed = claim(app.clone(), &id, "alice").await;
    store
        .fail_next(
            KeyKind::Custom("dead_letter_v2".into()),
            WriteOperation::ConditionalBatch,
            FaultTiming::After,
        )
        .unwrap();
    let body = json!({"claim_token":claimed["claim_token"]});
    assert_eq!(
        call(
            app.clone(),
            "POST",
            &format!("/v1/dlq/entries/{id}/replay"),
            "alice",
            body.clone()
        )
        .await
        .0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        call(
            app,
            "POST",
            &format!("/v1/dlq/entries/{id}/replay"),
            "alice",
            body
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn lost_result_commit_response_returns_receipt_without_resending() {
    let provider = Provider::new();
    let store = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
    let app = build_app(state(store.clone(), provider.clone()));
    let (id, original) = failure(app.clone()).await;
    let claimed = claim(app.clone(), &id, "alice").await;
    provider.fail.store(false, Ordering::SeqCst);
    *provider.lose_result_response.lock().unwrap() = Some(store);
    let path = format!("/v1/dlq/entries/{id}/replay");
    let body = json!({"claim_token":claimed["claim_token"]});
    assert_eq!(
        call(app.clone(), "POST", &path, "alice", body.clone())
            .await
            .0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    let (status, receipt) = call(app, "POST", &path, "alice", body).await;
    assert_eq!(status, StatusCode::OK, "{receipt}");
    assert_eq!(receipt["status"], "replayed");
    assert_eq!(receipt["action"]["id"], original.id.to_string());
    assert!(
        receipt["replay_outcome"]["body"].get("Executed").is_some(),
        "{receipt}"
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
}
