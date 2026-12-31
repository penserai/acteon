#![cfg(feature = "postgres")]

use std::sync::Arc;

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use tower::ServiceExt;

use acteon_core::TenantContext;
use acteon_gateway::GatewayBuilder;
use acteon_server::{
    api::AppState,
    auth::{
        AuthProvider,
        api_key::hash_api_key,
        config::{ApiKeyConfig, AuthFileConfig, AuthSettings, Grant},
    },
    config::ActeonConfig,
    timeline_factory,
};
use acteon_state_memory::{MemoryDistributedLock, MemoryStateStore};

fn database_url() -> String {
    std::env::var("DATABASE_URL")
        .or_else(|_| std::env::var("TIMELINE_POSTGRES_URL"))
        .unwrap_or_else(|_| "postgres://acteon:acteon@localhost:5432/acteon".into())
}

fn auth_config() -> AuthFileConfig {
    let grants = vec![Grant {
        tenants: vec!["*".into()],
        namespaces: vec!["*".into()],
        providers: vec!["*".into()],
        actions: vec!["*".into()],
        agent_id: None,
    }];
    AuthFileConfig {
        settings: AuthSettings {
            jwt_secret: "timeline-postgres-integration-secret".into(),
            jwt_expiry_seconds: 3600,
        },
        authority_revision: None,
        users: Vec::new(),
        api_keys: vec![
            ApiKeyConfig {
                name: "bank-a".into(),
                scope: TenantContext::new("prod", "bank-a"),
                authority_id: None,
                principal: None,
                key_hash: hash_api_key("bank-a-key").into(),
                role: "operator".into(),
                grants: grants.clone(),
            },
            ApiKeyConfig {
                name: "bank-b".into(),
                scope: TenantContext::new("prod", "bank-b"),
                authority_id: None,
                principal: None,
                key_hash: hash_api_key("bank-b-key").into(),
                role: "operator".into(),
                grants,
            },
        ],
    }
}

async fn call_json(
    app: axum::Router,
    method: &str,
    path: &str,
    key: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {key}"))
        .header("content-type", "application/json")
        .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, value)
}

#[tokio::test]
#[ignore = "requires PostgreSQL (DATABASE_URL)"]
async fn postgres_timeline_factory_and_http_routes_end_to_end() {
    let url = database_url();
    let table = format!("timeline_srv_{}", uuid::Uuid::new_v4().simple());
    let ledger_dir =
        std::env::temp_dir().join(format!("acteon-tl-pg-srv-{}", uuid::Uuid::new_v4()));

    // Verify backend = "audit" inherits PostgreSQL backend & URL cleanly.
    let inherited_cfg: ActeonConfig = toml::from_str(&format!(
        r#"
        [state]
        backend = "postgres"
        url = "{url}"

        [audit]
        enabled = true
        backend = "postgres"
        url = "{url}"

        [timeline]
        enabled = true
        backend = "audit"
        collection = "{table}"
        [timeline.ledger]
        directory = "{}"
        "#,
        ledger_dir.display()
    ))
    .unwrap();

    let state_store: Arc<dyn acteon_state::StateStore> = Arc::new(MemoryStateStore::new());
    // Also exercise `create_store` (used by `acteon-server migrate`) without touching disk ledger.
    let migrated_store = timeline_factory::create_store(&inherited_cfg, reqwest::Client::new())
        .await
        .expect("PostgreSQL timeline migration store must succeed")
        .expect("timeline must be enabled");
    drop(migrated_store);

    let timeline = timeline_factory::create(
        &inherited_cfg,
        Arc::clone(&state_store),
        reqwest::Client::new(),
    )
    .await
    .expect("PostgreSQL timeline factory must succeed")
    .expect("timeline must be enabled");

    let gateway = GatewayBuilder::new()
        .state(Arc::clone(&state_store))
        .lock(Arc::new(MemoryDistributedLock::new()))
        .build()
        .unwrap();
    let metrics = gateway.metrics_arc();
    let auth = Arc::new(AuthProvider::new(&auth_config(), Arc::clone(&state_store)).unwrap());
    let state = AppState {
        timeline: Some(Arc::clone(&timeline)),
        gateway: Arc::new(gateway),
        metrics,
        audit: None,
        analytics: None,
        auth: Some(auth),
        execution_authority: None,
        rate_limiter: None,
        embedding: None,
        embedding_metrics: None,
        connection_registry: None,
        a2a_discovery_cache: Arc::new(
            acteon_server::api::a2a_discovery_cache::DiscoveryCache::new(),
        ),
        dispatch_semaphore: Arc::new(tokio::sync::Semaphore::new(64)),
        config: acteon_server::config::ConfigSnapshot::default(),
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
    };
    let app = acteon_server::api::router(state);

    // 1. Simplified append event over REST (no Kafka).
    let (status, receipt) = call_json(
        app.clone(),
        "POST",
        "/v1/timeline/events",
        "bank-a-key",
        Some(json!({
            "event": {
                "eventGroup": "payments-batch-1",
                "eventType": "payment.settled",
                "message": "Settled wire transfer",
                "attributes": { "region": "us-east-1", "amount": 5000 }
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{receipt}");
    assert_eq!(receipt["source"], "api");
    assert_eq!(receipt["disposition"], "applied");
    let event_id = receipt["eventId"].as_str().unwrap().to_owned();

    // 2. Batch append over REST.
    let (status, batch) = call_json(
        app.clone(),
        "POST",
        "/v1/timeline/events/batch",
        "bank-a-key",
        Some(json!({
            "events": [
                {
                    "source": "fraud-engine",
                    "eventId": "chk-1",
                    "eventGroup": "payments-batch-1",
                    "eventType": "payment.checked",
                    "occurredAt": "2026-10-24T12:00:00Z",
                    "attributes": { "region": "us-east-1", "risk": "low" }
                }
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{batch}");
    assert_eq!(batch["results"][0]["receipt"]["disposition"], "applied");

    // 3. Query with CEL predicate on PostgreSQL GIN indexes + verify tenant isolation.
    let (status, page) = call_json(
        app.clone(),
        "POST",
        "/v1/timeline/query",
        "bank-a-key",
        Some(json!({
            "query": {
                "eventGroup": "payments-batch-1",
                "filter": r#"attributes.region == "us-east-1" && (attributes.amount == 5000 || attributes.risk == "low")"#,
                "limit": 10
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["events"].as_array().unwrap().len(), 2);

    let (status, other_page) = call_json(
        app.clone(),
        "POST",
        "/v1/timeline/query",
        "bank-b-key",
        Some(json!({ "query": { "eventGroup": "payments-batch-1" } })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{other_page}");
    assert!(other_page["events"].as_array().unwrap().is_empty());

    // 4. Point GET by assigned source + eventId.
    let (status, fetched) = call_json(
        app.clone(),
        "GET",
        &format!("/v1/timeline/events/api/{event_id}"),
        "bank-a-key",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{fetched}");
    assert_eq!(fetched["event"]["eventType"], "payment.settled");

    let (status, _) = call_json(
        app,
        "GET",
        &format!("/v1/timeline/events/api/{event_id}"),
        "bank-b-key",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Cleanup test table and ledger dir.
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .unwrap();
    sqlx::query(&format!("DROP TABLE IF EXISTS {table}"))
        .execute(&pool)
        .await
        .unwrap();
    drop(timeline);
    let _ = std::fs::remove_dir_all(&ledger_dir);
}
