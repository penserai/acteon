pub mod a2a;
pub mod a2a_discovery;
pub mod a2a_discovery_cache;
pub mod a2a_push;
pub mod a2a_push_worker;
pub mod a2a_ssrf;
pub mod agent_services;
pub mod alerting;
pub mod analytics;
pub mod approvals;
pub mod audit;
pub mod auth;
pub mod bus;
pub mod bus_sessions;
pub mod bus_stages;
mod catalog_page;
pub mod chains;
pub mod circuit_breakers;
pub mod compliance;
pub mod config;
pub mod dispatch;
pub mod dlq;
pub mod embeddings;
pub mod events;
pub mod executions;
pub mod federation;
pub mod governance;
pub mod groups;
pub mod health;
pub mod openapi;
pub mod plugins;
pub mod prometheus;
pub mod provider_health;
pub mod queues;
pub mod quotas;
pub mod recurring;
mod registry_guard;
pub mod replay;
pub mod retention;
pub mod routes;
pub mod rules;
mod schedule_mutations;
pub mod schemas;
pub mod signing_keys;
pub mod silences;
pub mod stream;
pub mod subscribe;
pub mod swarm;
pub mod templates;
pub mod time_intervals;
pub mod timeline;
pub mod trace_context;
pub mod verify;
pub mod wire_schema;
pub mod workflows;
pub mod workforce;

use std::sync::Arc;

use axum::Router;
use axum::middleware;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::services::ServeDir;
use tower_http::trace::TraceLayer;
use utoipa::OpenApi;
use utoipa_swagger_ui::SwaggerUi;

use acteon_audit::AnalyticsStore;
use acteon_audit::store::AuditStore;
use acteon_embedding::EmbeddingMetrics;
use acteon_gateway::{Gateway, GatewayMetrics};
use acteon_rules::EmbeddingEvalSupport;

use self::stream::ConnectionRegistry;

use crate::auth::AuthProvider;
use crate::auth::middleware::AuthLayer;
use crate::config::ConfigSnapshot;
use crate::quotas_loader::StaticQuotasHandle;
use crate::ratelimit::RateLimiter;
use crate::ratelimit::middleware::RateLimitLayer;
use crate::templates_loader::StaticTemplatesHandle;

pub use self::verify::SignatureVerifier;

use self::openapi::ApiDoc;

/// Shared application state passed to all handlers.
#[derive(Clone)]
pub struct AppState {
    /// Independent tenant timeline subsystem.
    pub timeline: Option<Arc<acteon_timeline::TimelineService>>,
    /// The gateway instance.
    pub gateway: Arc<Gateway>,
    /// Shared atomic metric counters for hot-path handlers.
    pub metrics: Arc<GatewayMetrics>,
    /// Optional audit store (None when audit is disabled).
    pub audit: Option<Arc<dyn AuditStore>>,
    /// Optional analytics store (None when audit is disabled).
    pub analytics: Option<Arc<dyn AnalyticsStore>>,
    /// Optional auth provider (None when auth is disabled).
    pub auth: Option<Arc<AuthProvider>>,
    /// Trusted execution installation; all state uses the configured backend.
    pub execution_authority: Option<Arc<crate::execution_authority::ExecutionAuthorityRuntime>>,
    /// Optional rate limiter (None when rate limiting is disabled).
    pub rate_limiter: Option<Arc<RateLimiter>>,
    /// Optional embedding support for similarity testing (None when embedding is disabled).
    pub embedding: Option<Arc<dyn EmbeddingEvalSupport>>,
    /// Optional embedding metrics handle (None when embedding is disabled).
    pub embedding_metrics: Option<Arc<EmbeddingMetrics>>,
    /// Per-tenant SSE connection limit registry.
    pub connection_registry: Option<Arc<ConnectionRegistry>>,
    /// Short-TTL cache in front of `.well-known/agent.json` and the
    /// authenticated extended-card lookup. Caches the resolved
    /// tenant card so a tenant with thousands of registered agents
    /// doesn't pay for a full `scan_keys` on every discovery call.
    pub a2a_discovery_cache: Arc<a2a_discovery_cache::DiscoveryCache>,
    /// Semaphore for limiting concurrent dispatch operations.
    pub dispatch_semaphore: Arc<tokio::sync::Semaphore>,
    /// Sanitized configuration snapshot (secrets masked).
    pub config: ConfigSnapshot,
    /// Path to the static quotas TOML file plus a manual reload
    /// nudger. `None` when no `policies_file` is configured.
    /// `POST /v1/quotas/reload` writes through the nudger so an
    /// optional file watcher coalesces with manual reloads.
    pub static_quotas: Option<StaticQuotasHandle>,
    /// Path to the static templates TOML manifest plus a manual
    /// reload nudger. `None` when no `manifest_file` is configured.
    pub static_templates: Option<StaticTemplatesHandle>,
    /// Path to the Admin UI static files.
    pub ui_path: Option<String>,
    /// Whether the Admin UI is enabled.
    pub ui_enabled: bool,
    /// Allowed CORS origins (empty = same-origin only).
    pub cors_allowed_origins: Vec<String>,
    /// Optional signature verifier for Ed25519 action signing.
    pub signature_verifier: Option<Arc<SignatureVerifier>>,
    /// Replay protection config: (enabled, `ttl_seconds`).
    pub replay_protection: Option<(bool, u64)>,
    /// Swarm provider registry (None when the `swarm` feature is disabled
    /// or no `swarm`-type provider is configured).
    #[cfg(feature = "swarm")]
    pub swarm_registry: Option<std::sync::Arc<acteon_swarm_provider::SwarmRunRegistry>>,
    /// Agentic bus backend (None when the `bus` feature is disabled or
    /// `[bus].enabled = false`).
    #[cfg(feature = "bus")]
    pub bus_backend: Option<acteon_bus::SharedBackend>,
    /// Compiled-schema registry for publish-edge validation. Always
    /// constructed with the bus feature; stays empty until schemas are
    /// registered.
    #[cfg(feature = "bus")]
    pub bus_schema_validator: acteon_bus::SchemaValidator,
    #[cfg(feature = "bus")]
    pub bus_sessions: Arc<crate::bus_sessions::BusSessionRegistry>,
}

/// Build the Axum router with all API routes, middleware, and Swagger UI.
pub fn router(state: AppState) -> Router {
    let public = routes::public_router();
    let protected = routes::protected_router()
        // A checked role ceiling protects every registered endpoint.
        .route_layer(middleware::from_fn(
            crate::auth::route_permissions::authorize_route,
        ))
        .layer(RateLimitLayer::new(state.rate_limiter.clone()))
        .layer(AuthLayer::new(state.auth.clone()));

    let mut router = Router::new()
        .merge(public)
        .merge(protected)
        // Swagger UI must be merged BEFORE the UI fallback, otherwise the fallback
        // will swallow /swagger-ui requests.
        // Pass the generated document as JSON so the UI and schema generator
        // can be upgraded independently.
        .merge(SwaggerUi::new("/swagger-ui").external_url_unchecked(
            "/api-doc/openapi.json",
            serde_json::json!(ApiDoc::openapi()),
        ));

    // Serve Admin UI static files if enabled and path is provided.
    if let Some(path_str) = state.ui_path.as_ref().filter(|_| state.ui_enabled) {
        let path = std::path::PathBuf::from(path_str);
        if path.exists() {
            let index_path = path.join("index.html");
            router = router.fallback_service(
                ServeDir::new(path).fallback(tower_http::services::ServeFile::new(index_path)),
            );
        } else {
            tracing::warn!(
                path = %path.display(),
                "Admin UI directory not found, UI will not be served"
            );
        }
    }

    let cors = if state.cors_allowed_origins.is_empty() {
        CorsLayer::new()
    } else {
        let origins: Vec<axum::http::HeaderValue> = state
            .cors_allowed_origins
            .iter()
            .filter_map(|o| o.parse().ok())
            .collect();
        CorsLayer::new()
            .allow_origin(AllowOrigin::list(origins))
            .allow_methods(tower_http::cors::Any)
            .allow_headers(tower_http::cors::Any)
            .expose_headers([
                axum::http::HeaderName::from_static("x-acteon-agent-source-context"),
                axum::http::HeaderName::from_static("a2a-version"),
            ])
    };

    router
        .with_state(state)
        // Baseline HTTP security headers (clickjacking, MIME sniffing, referrer, CSP).
        .layer(middleware::from_fn(apply_security_headers))
        // W3C Trace Context propagation (extracts traceparent/tracestate from
        // incoming requests so OTel can link server spans to the caller's trace).
        .layer(middleware::from_fn(trace_context::propagate_trace_context))
        .layer(TraceLayer::new_for_http())
        .layer(cors)
}

/// Attach baseline HTTP security headers to every response without
/// overwriting route-specific headers.
async fn apply_security_headers(
    request: axum::extract::Request,
    next: middleware::Next,
) -> axum::response::Response {
    use axum::http::header::{HeaderName, HeaderValue};

    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers
        .entry(HeaderName::from_static("x-content-type-options"))
        .or_insert_with(|| HeaderValue::from_static("nosniff"));
    headers
        .entry(HeaderName::from_static("x-frame-options"))
        .or_insert_with(|| HeaderValue::from_static("DENY"));
    headers
        .entry(HeaderName::from_static("referrer-policy"))
        .or_insert_with(|| HeaderValue::from_static("no-referrer"));
    headers
        .entry(HeaderName::from_static("content-security-policy"))
        .or_insert_with(|| {
            HeaderValue::from_static(
                "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline' https://fonts.googleapis.com; font-src 'self' https://fonts.gstatic.com data:; img-src 'self' data: blob:; connect-src 'self'; frame-ancestors 'none'; base-uri 'self'; form-action 'self'",
            )
        });
    response
}
