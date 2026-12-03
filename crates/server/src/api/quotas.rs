//! Quota policy API endpoints.
//!
//! CRUD operations and usage queries for tenant quota policies.

use crate::auth::context::{ScopedJson, ScopedQuery};
use std::collections::HashMap;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use acteon_core::{
    MAX_WINDOW_SECONDS, OverageBehavior, QuotaPolicy, QuotaUsage, QuotaWindow,
    compute_window_boundaries, quota_counter_key, validate_quota_scope_identifier,
};
use acteon_state::{KeyKind, StateKey};

use super::AppState;
use super::schemas::ErrorResponse;
use crate::auth::identity::CallerIdentity;
use crate::auth::role::Permission;

// ---------------------------------------------------------------------------
// Request / response types
// ---------------------------------------------------------------------------

/// Request body for creating a quota policy.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateQuotaRequest {
    /// Whether this quota is active. Omission preserves enabled-by-default behavior.
    #[serde(default = "default_enabled")]
    #[schema(default = true)]
    pub enabled: bool,
    /// Namespace this quota applies to.
    #[schema(example = "notifications")]
    #[schema(ignore)]
    pub namespace: String,
    /// Tenant this quota applies to.
    #[schema(example = "tenant-1")]
    #[schema(ignore)]
    pub tenant: String,
    /// Optional provider scope. When omitted, the policy is
    /// generic and counts every dispatch for the tenant. When set,
    /// only dispatches whose `action.provider` equals this value
    /// count against (and are enforced by) this policy.
    #[serde(default)]
    #[schema(example = "slack")]
    pub provider: Option<String>,
    /// Optional principal (caller) scope. When omitted, the policy
    /// counts every caller. When set, only dispatches made by the
    /// matching caller (API key name or JWT subject) count against
    /// this policy. Unauthenticated and internal (chain step,
    /// scheduled, recurring) dispatches never match a
    /// principal-scoped policy.
    #[serde(default)]
    #[schema(example = "svc-billing")]
    pub principal: Option<String>,
    /// Whether this policy applies per-principal. When true, a
    /// separate counter is maintained for every unique principal
    /// that matches the policy's other dimensions.
    #[serde(default)]
    pub per_principal: bool,
    /// Maximum number of actions allowed per window.
    #[schema(example = 1000)]
    #[schema(minimum = 1)]
    pub max_actions: u64,
    /// Time window: `"hourly"`, `"daily"`, `"weekly"`, `"monthly"`, or a custom
    /// number of seconds (as an integer).
    #[schema(example = "daily")]
    pub window: String,
    /// Behavior when the quota is exceeded.
    pub overage_behavior: OverageBehavior,
    /// Optional human-readable description.
    #[serde(default)]
    pub description: Option<String>,
    /// Arbitrary key-value labels.
    #[serde(default)]
    pub labels: HashMap<String, String>,
}

/// Request body for updating a quota policy.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateQuotaRequest {
    /// Updated maximum actions per window.
    #[serde(default)]
    #[schema(minimum = 1)]
    pub max_actions: Option<u64>,
    /// Updated time window.
    #[serde(default)]
    pub window: Option<String>,
    /// Updated overage behavior.
    #[serde(default)]
    pub overage_behavior: Option<OverageBehavior>,
    /// Updated enabled state.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Updated per-principal state.
    #[serde(default)]
    pub per_principal: Option<bool>,
    /// Updated description.
    #[serde(default)]
    pub description: Option<String>,
    /// Updated labels.
    #[serde(default)]
    pub labels: Option<HashMap<String, String>>,
}

/// Full quota policy response (includes optional current usage).
#[derive(Debug, Serialize, ToSchema)]
pub struct QuotaResponse {
    /// Unique quota policy ID.
    pub id: String,
    /// Namespace.
    pub namespace: String,
    /// Tenant.
    pub tenant: String,
    /// Optional provider scope (`None` = generic catch-all).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Optional principal (caller) scope (`None` = applies to every caller).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub principal: Option<String>,
    /// Whether this quota applies per-principal.
    pub per_principal: bool,
    /// Maximum actions per window.
    #[schema(minimum = 1)]
    pub max_actions: u64,
    /// Time window.
    pub window: QuotaWindow,
    /// Overage behavior.
    pub overage_behavior: OverageBehavior,
    /// Whether this quota is currently active.
    pub enabled: bool,
    /// When the quota was created.
    pub created_at: DateTime<Utc>,
    /// When the quota was last updated.
    pub updated_at: DateTime<Utc>,
    /// Optional description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Arbitrary labels.
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub labels: HashMap<String, String>,
    /// Current usage (populated on single-get requests).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<QuotaUsageResponse>,
}

/// Current usage snapshot for a quota policy.
#[derive(Debug, Serialize, ToSchema)]
pub struct QuotaUsageResponse {
    /// Actions used in the current window.
    pub used: u64,
    /// Maximum actions allowed.
    pub limit: u64,
    /// Remaining actions.
    pub remaining: u64,
    /// When the current window resets.
    pub resets_at: DateTime<Utc>,
}

/// Response for listing quota policies.
#[derive(Debug, Serialize, ToSchema)]
pub struct ListQuotasResponse {
    /// List of quota policies.
    pub quotas: Vec<QuotaResponse>,
    /// Total count of results returned.
    pub count: usize,
}

/// Query parameters for listing quota policies.
#[derive(Debug, Deserialize, IntoParams)]
pub struct ListQuotasParams {
    /// Filter by namespace (optional).
    #[serde(default)]
    #[param(ignore)]
    pub namespace: Option<String>,
    /// Filter by tenant (optional).
    #[serde(default)]
    #[param(ignore)]
    pub tenant: Option<String>,
    /// Filter by provider scope (optional). Pass the literal string
    /// `generic` to match only policies without a provider scope
    /// (`provider: None`), or a provider name to match only
    /// per-provider policies for that provider.
    #[serde(default)]
    pub provider: Option<String>,
    /// Filter by principal (caller) scope (optional). Pass the
    /// literal string `any` to match only policies without a
    /// principal scope (`principal: None`), or a caller id to
    /// match only policies scoped to that caller.
    #[serde(default)]
    pub principal: Option<String>,
    /// Maximum number of results (default: 100).
    #[serde(default = "default_limit")]
    pub limit: usize,
    /// Number of results to skip (default: 0).
    #[serde(default)]
    pub offset: usize,
}

fn default_enabled() -> bool {
    true
}

fn default_limit() -> usize {
    100
}

const QUOTA_INDEX_CAS_ATTEMPTS: usize = 8;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Parse a window string into a [`QuotaWindow`].
fn parse_window(s: &str) -> Result<QuotaWindow, String> {
    match s {
        "hourly" => Ok(QuotaWindow::Hourly),
        "daily" => Ok(QuotaWindow::Daily),
        "weekly" => Ok(QuotaWindow::Weekly),
        "monthly" => Ok(QuotaWindow::Monthly),
        other => other
            .parse::<u64>()
            .map_err(|_| format!("invalid window: {other} (expected hourly/daily/weekly/monthly or seconds as integer)"))
            .and_then(|seconds| {
                if seconds == 0 {
                    Err("invalid window: custom seconds must be greater than 0".to_string())
                } else if seconds > MAX_WINDOW_SECONDS {
                    Err(format!(
                        "invalid window: custom seconds must not exceed {MAX_WINDOW_SECONDS}"
                    ))
                } else {
                    Ok(QuotaWindow::Custom { seconds })
                }
            }),
    }
}

/// Build a [`QuotaResponse`] from a [`QuotaPolicy`] with optional usage.
fn policy_to_response(policy: &QuotaPolicy, usage: Option<QuotaUsageResponse>) -> QuotaResponse {
    QuotaResponse {
        id: policy.id.clone(),
        namespace: policy.namespace.clone(),
        tenant: policy.tenant.clone(),
        provider: policy.provider.clone(),
        principal: policy.principal.clone(),
        per_principal: policy.per_principal,
        max_actions: policy.max_actions,
        window: policy.window.clone(),
        overage_behavior: policy.overage_behavior.clone(),
        enabled: policy.enabled,
        created_at: policy.created_at,
        updated_at: policy.updated_at,
        description: policy.description.clone(),
        labels: policy.labels.clone(),
        usage,
    }
}

/// Build a [`StateKey`] for a quota policy by its ID.
fn quota_state_key(id: &str) -> StateKey {
    crate::quota_operations::policy_key(id)
}

/// Build a [`StateKey`] for the `namespace:tenant` → policy-ID(s) index.
///
/// This secondary index enables O(1) lookups by `(namespace, tenant)` in
/// both the API (for duplicate detection) and the gateway cold path.
/// Since Phase 3, the value is a JSON array of policy IDs so that
/// generic + per-provider policies for the same tenant can coexist.
fn quota_index_key(namespace: &str, tenant: &str) -> StateKey {
    crate::quota_operations::index_key(namespace, tenant)
}

/// Read the list of policy IDs stored at a quota index key.
///
/// Accepts both the current format (JSON array of IDs) and the
/// pre-Phase-3 format (bare UUID string), returning an empty
/// `Vec` when the index key is absent.
async fn read_quota_index(
    state_store: &dyn acteon_state::StateStore,
    idx_key: &StateKey,
) -> Result<Vec<String>, String> {
    crate::quota_operations::read_index(state_store, idx_key)
        .await
        .map_err(|error| error.to_string())
}

/// Load a [`QuotaPolicy`] from the state store by ID via direct key lookup.
async fn load_quota(
    state_store: &dyn acteon_state::StateStore,
    id: &str,
) -> Result<Option<QuotaPolicy>, String> {
    crate::quota_operations::load(state_store, id)
        .await
        .map_err(|error| error.to_string())
}

/// Find another policy with the same enforcement scope.
async fn find_duplicate_quota_scope(
    state_store: &dyn acteon_state::StateStore,
    policy: &QuotaPolicy,
) -> Result<Option<String>, String> {
    let ids = read_quota_index(
        state_store,
        &quota_index_key(&policy.namespace, &policy.tenant),
    )
    .await?;
    for candidate_id in ids {
        if candidate_id == policy.id {
            continue;
        }
        let Some(candidate) = load_quota(state_store, &candidate_id).await? else {
            continue;
        };
        if candidate.provider == policy.provider
            && candidate.principal == policy.principal
            && candidate.per_principal == policy.per_principal
        {
            return Ok(Some(candidate_id));
        }
    }
    Ok(None)
}

fn apply_quota_update(policy: &mut QuotaPolicy, req: &UpdateQuotaRequest) -> Result<(), String> {
    if let Some(max) = req.max_actions {
        policy.max_actions = max;
    }
    if let Some(ref window) = req.window {
        policy.window = parse_window(window)?;
    }
    if let Some(ref behavior) = req.overage_behavior {
        policy.overage_behavior = behavior.clone();
    }
    if let Some(enabled) = req.enabled {
        policy.enabled = enabled;
    }
    if let Some(per_principal) = req.per_principal {
        policy.per_principal = per_principal;
    }
    if let Some(ref description) = req.description {
        policy.description = Some(description.clone());
    }
    if let Some(ref labels) = req.labels {
        policy.labels.clone_from(labels);
    }
    policy.validate_scope()
}

/// Read the current quota usage counter for a policy.
async fn read_usage(
    state_store: &dyn acteon_state::StateStore,
    policy: &QuotaPolicy,
) -> Result<QuotaUsageResponse, String> {
    let now = Utc::now();
    // Fail-closed for corrupt/rejected policies: surface zero used
    // and the configured limit rather than panicking. The
    // validation layers (API + builder + cold-path loader) should
    // keep us from reaching this branch in normal operation.
    let Some(counter_id) = quota_counter_key(
        &policy.namespace,
        &policy.tenant,
        policy.principal.as_deref(),
        policy.provider.as_deref(),
        &policy.window,
        &now,
    ) else {
        let resets_at = now;
        return Ok(QuotaUsageResponse {
            used: 0,
            limit: policy.max_actions,
            remaining: policy.max_actions,
            resets_at,
        });
    };
    let counter_key = StateKey::new(
        policy.namespace.as_str(),
        policy.tenant.as_str(),
        KeyKind::QuotaUsage,
        &counter_id,
    );

    let current_str = state_store
        .get(&counter_key)
        .await
        .map_err(|e| e.to_string())?;
    let used: u64 = current_str.and_then(|s| s.parse().ok()).unwrap_or(0);
    let (_, resets_at) = compute_window_boundaries(&policy.window, &now);

    Ok(QuotaUsageResponse {
        used,
        limit: policy.max_actions,
        remaining: policy.max_actions.saturating_sub(used),
        resets_at,
    })
}

/// Build a JSON error response with the given status code.
fn error_response(status: StatusCode, message: &str) -> axum::response::Response {
    (
        status,
        Json(serde_json::json!(ErrorResponse {
            error: message.to_owned(),
        })),
    )
        .into_response()
}

/// `403 Forbidden` for a caller whose grants don't cover `(namespace, tenant)`.
fn tenant_forbidden(namespace: &str, tenant: &str) -> axum::response::Response {
    error_response(
        StatusCode::FORBIDDEN,
        &format!("forbidden: no grant covers tenant={tenant} namespace={namespace}"),
    )
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

/// `POST /v1/quotas` -- create a quota policy.
#[utoipa::path(
    post,
    path = "/v1/quotas",
    tag = "Quotas",
    summary = "Create a quota policy",
    description = "Creates a new tenant quota policy. Validates the window and stores the policy in both the state store and the gateway.",
    request_body(content = CreateQuotaRequest, description = "Quota policy definition"),
    responses(
        (status = 201, description = "Quota policy created", body = QuotaResponse),
        (status = 400, description = "Validation error", body = ErrorResponse),
        (status = 409, description = "A quota policy already exists for this namespace:tenant", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    )
)]
#[allow(clippy::too_many_lines)]
pub async fn create_quota(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    ScopedJson(req): ScopedJson<CreateQuotaRequest>,
) -> impl IntoResponse {
    if !identity.can_manage_scope(&req.tenant, &req.namespace) {
        return tenant_forbidden(&req.namespace, &req.tenant);
    }
    // Validate identifiers first — reject colon injection and
    // oversized names before we touch the state store.
    if let Err(e) = validate_quota_scope_identifier(&req.namespace) {
        return error_response(StatusCode::BAD_REQUEST, &format!("invalid namespace: {e}"));
    }
    if let Err(e) = validate_quota_scope_identifier(&req.tenant) {
        return error_response(StatusCode::BAD_REQUEST, &format!("invalid tenant: {e}"));
    }
    if let Some(ref p) = req.provider
        && let Err(e) = validate_quota_scope_identifier(p)
    {
        return error_response(StatusCode::BAD_REQUEST, &format!("invalid provider: {e}"));
    }
    if let Some(ref p) = req.principal
        && let Err(e) = validate_quota_scope_identifier(p)
    {
        return error_response(StatusCode::BAD_REQUEST, &format!("invalid principal: {e}"));
    }
    // Validate window.
    let window = match parse_window(&req.window) {
        Ok(w) => w,
        Err(e) => return error_response(StatusCode::BAD_REQUEST, &e),
    };
    if req.max_actions == 0 {
        return error_response(
            StatusCode::BAD_REQUEST,
            "max_actions must be greater than 0",
        );
    }

    let gw = state.gateway.as_ref();
    let state_store = gw.state_store();

    let now = Utc::now();
    let id = uuid::Uuid::new_v4().to_string();

    let policy = QuotaPolicy {
        id: id.clone(),
        namespace: req.namespace.clone(),
        tenant: req.tenant.clone(),
        provider: req.provider.clone(),
        principal: req.principal.clone(),
        per_principal: req.per_principal,
        max_actions: req.max_actions,
        window,
        overage_behavior: req.overage_behavior,
        enabled: req.enabled,
        created_at: now,
        updated_at: now,
        description: req.description,
        labels: req.labels,
    };

    if let Err(error) = crate::quota_operations::create(state_store.as_ref(), &policy).await {
        let status = match error {
            crate::quota_operations::QuotaMutationError::Conflict(_) => StatusCode::CONFLICT,
            crate::quota_operations::QuotaMutationError::Invalid(_) => StatusCode::BAD_REQUEST,
            crate::quota_operations::QuotaMutationError::Internal(_) => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
        };
        return error_response(status, &error.to_string());
    }

    // Register in gateway (uses interior mutability via RwLock).
    let gw = state.gateway.as_ref();
    gw.set_quota_policy(policy.clone());

    let resp = policy_to_response(&policy, None);
    (StatusCode::CREATED, Json(serde_json::json!(resp))).into_response()
}

/// `GET /v1/quotas` -- list quota policies.
#[utoipa::path(
    get,
    path = "/v1/quotas",
    tag = "Quotas",
    summary = "List quota policies",
    description = "Returns quota policies, optionally filtered by namespace and tenant.",
    params(ListQuotasParams),
    responses(
        (status = 200, description = "Quota policy list", body = ListQuotasResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    )
)]
pub async fn list_quotas(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    ScopedQuery(params): ScopedQuery<ListQuotasParams>,
) -> impl IntoResponse {
    let gw = state.gateway.as_ref();
    let state_store = gw.state_store();

    let results = match state_store.scan_keys_by_kind(KeyKind::Quota).await {
        Ok(r) => r,
        Err(e) => {
            return error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string());
        }
    };

    let mut quotas: Vec<QuotaResponse> = Vec::new();
    let mut skipped = 0usize;

    for (_key, value) in results {
        let Ok(policy) = serde_json::from_str::<QuotaPolicy>(&value) else {
            continue;
        };

        // Tenant authorization: only surface policies the caller's grants
        // cover (hierarchical). Prevents cross-tenant enumeration.
        if !identity.can_manage_scope(&policy.tenant, &policy.namespace) {
            continue;
        }

        // Apply namespace filter.
        if let Some(ref ns) = params.namespace
            && policy.namespace != *ns
        {
            continue;
        }

        // Apply tenant filter.
        if let Some(ref t) = params.tenant
            && policy.tenant != *t
        {
            continue;
        }

        // Apply provider filter: `"generic"` matches only policies
        // without a provider scope; any other value matches only
        // policies with an exact provider match.
        if let Some(ref p) = params.provider {
            let matches = if p == "generic" {
                policy.provider.is_none()
            } else {
                policy.provider.as_deref() == Some(p.as_str())
            };
            if !matches {
                continue;
            }
        }

        // Apply principal filter: `"any"` matches only policies
        // without a principal scope; any other value matches only
        // policies scoped to that exact caller.
        if let Some(ref pn) = params.principal {
            let matches = if pn == "any" {
                policy.principal.is_none()
            } else {
                policy.principal.as_deref() == Some(pn.as_str())
            };
            if !matches {
                continue;
            }
        }

        // Offset-based pagination.
        if skipped < params.offset {
            skipped += 1;
            continue;
        }

        if quotas.len() >= params.limit {
            break;
        }

        quotas.push(policy_to_response(&policy, None));
    }

    let count = quotas.len();
    (
        StatusCode::OK,
        Json(serde_json::json!(ListQuotasResponse { quotas, count })),
    )
        .into_response()
}

/// `GET /v1/quotas/{id}` -- get a single quota policy with usage.
#[utoipa::path(
    get,
    path = "/v1/quotas/{id}",
    tag = "Quotas",
    summary = "Get quota policy details",
    description = "Returns the full details of a quota policy including current usage.",
    params(("id" = String, Path, description = "Quota policy ID")),
    responses(
        (status = 200, description = "Quota policy details", body = QuotaResponse),
        (status = 404, description = "Not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    )
)]
pub async fn get_quota(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let gw = state.gateway.as_ref();
    let state_store = gw.state_store();

    match load_quota(state_store.as_ref(), &id).await {
        Ok(Some(policy)) => {
            if !identity.can_manage_scope(&policy.tenant, &policy.namespace) {
                return tenant_forbidden(&policy.namespace, &policy.tenant);
            }
            let usage = read_usage(state_store.as_ref(), &policy).await.ok();
            (
                StatusCode::OK,
                Json(serde_json::json!(policy_to_response(&policy, usage))),
            )
                .into_response()
        }
        Ok(None) => error_response(
            StatusCode::NOT_FOUND,
            &format!("quota policy not found: {id}"),
        ),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

/// `PUT /v1/quotas/{id}` -- update a quota policy.
#[utoipa::path(
    put,
    path = "/v1/quotas/{id}",
    tag = "Quotas",
    summary = "Update a quota policy",
    description = "Updates fields of an existing quota policy.",
    params(("id" = String, Path, description = "Quota policy ID")),
    request_body(content = UpdateQuotaRequest, description = "Fields to update"),
    responses(
        (status = 200, description = "Updated quota policy", body = QuotaResponse),
        (status = 400, description = "Validation error", body = ErrorResponse),
        (status = 422, description = "Unknown or immutable update field"),
        (status = 404, description = "Not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    )
)]
pub async fn update_quota(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    Path(id): Path<String>,
    Json(req): Json<UpdateQuotaRequest>,
) -> impl IntoResponse {
    let gw = state.gateway.as_ref();
    let state_store = gw.state_store();

    let key = quota_state_key(&id);
    let mut committed = None;
    for _ in 0..QUOTA_INDEX_CAS_ATTEMPTS {
        let (raw, version) = match state_store.get_versioned(&key).await {
            Ok(Some(value)) => value,
            Ok(None) => {
                return error_response(
                    StatusCode::NOT_FOUND,
                    &format!("quota policy not found: {id}"),
                );
            }
            Err(error) => {
                return error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string());
            }
        };
        let mut policy: QuotaPolicy = match serde_json::from_str(&raw) {
            Ok(policy) => policy,
            Err(error) => {
                return error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string());
            }
        };
        if !identity.can_manage_scope(&policy.tenant, &policy.namespace) {
            return tenant_forbidden(&policy.namespace, &policy.tenant);
        }
        if let Err(error) = apply_quota_update(&mut policy, &req) {
            return error_response(StatusCode::BAD_REQUEST, &error);
        }
        match find_duplicate_quota_scope(state_store.as_ref(), &policy).await {
            Ok(Some(existing_id)) => {
                return error_response(
                    StatusCode::CONFLICT,
                    &format!("quota policy scope conflicts with existing policy {existing_id}"),
                );
            }
            Ok(None) => {}
            Err(error) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, &error),
        }
        policy.updated_at = Utc::now();
        let data = match serde_json::to_string(&policy) {
            Ok(data) => data,
            Err(error) => {
                return error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string());
            }
        };
        match state_store
            .compare_and_swap(&key, version, &data, None)
            .await
        {
            Ok(acteon_state::CasResult::Ok) => {
                committed = Some(policy);
                break;
            }
            Ok(acteon_state::CasResult::Conflict { .. }) => {}
            Err(error) => {
                return error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string());
            }
        }
    }
    let Some(policy) = committed else {
        return error_response(
            StatusCode::CONFLICT,
            "quota policy is changing too quickly; retry the request",
        );
    };

    // Update gateway (uses interior mutability via RwLock).
    let gw = state.gateway.as_ref();
    gw.set_quota_policy(policy.clone());

    let resp = policy_to_response(&policy, None);
    (StatusCode::OK, Json(serde_json::json!(resp))).into_response()
}

/// `DELETE /v1/quotas/{id}` -- delete a quota policy.
#[utoipa::path(
    delete,
    path = "/v1/quotas/{id}",
    tag = "Quotas",
    summary = "Delete a quota policy",
    description = "Removes a quota policy from both the state store and the gateway.",
    params(("id" = String, Path, description = "Quota policy ID")),
    responses(
        (status = 204, description = "Quota policy deleted"),
        (status = 409, description = "Policy changed or was recreated during deletion", body = ErrorResponse),
        (status = 404, description = "Not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    )
)]
pub async fn delete_quota(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let gw = state.gateway.as_ref();
    let state_store = gw.state_store();

    let policy = match load_quota(state_store.as_ref(), &id).await {
        Ok(Some(p)) => p,
        Ok(None) => {
            return error_response(
                StatusCode::NOT_FOUND,
                &format!("quota policy not found: {id}"),
            );
        }
        Err(e) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };

    if !identity.can_manage_scope(&policy.tenant, &policy.namespace) {
        return tenant_forbidden(&policy.namespace, &policy.tenant);
    }

    // Delete the exact canonical incarnation that remains inside the caller's
    // authorized scope. This prevents a stale request from erasing an ID that
    // was concurrently deleted and recreated for another tenant.
    let deleted = match crate::quota_operations::delete_canonical(
        state_store.as_ref(),
        &id,
        &policy.namespace,
        &policy.tenant,
        None,
    )
    .await
    {
        Ok(Some(deleted)) => deleted,
        Ok(None) => {
            return error_response(
                StatusCode::NOT_FOUND,
                &format!("quota policy not found: {id}"),
            );
        }
        Err(crate::quota_operations::QuotaMutationError::Conflict(message)) => {
            return error_response(StatusCode::CONFLICT, &message);
        }
        Err(error) => {
            return error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string());
        }
    };

    // Canonical and secondary-index persistence are now gone, so remove the
    // runtime projection.
    gw.remove_quota_policy_by_id(&deleted.namespace, &deleted.tenant, &id);

    StatusCode::NO_CONTENT.into_response()
}

/// `GET /v1/quotas/{id}/usage` -- get current usage for a quota.
#[utoipa::path(
    get,
    path = "/v1/quotas/{id}/usage",
    tag = "Quotas",
    summary = "Get quota usage",
    description = "Returns the current usage counters for a quota policy in the active window.",
    params(("id" = String, Path, description = "Quota policy ID")),
    responses(
        (status = 200, description = "Quota usage", body = QuotaUsage),
        (status = 404, description = "Not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    )
)]
pub async fn get_quota_usage(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let gw = state.gateway.as_ref();
    let state_store = gw.state_store();

    let policy = match load_quota(state_store.as_ref(), &id).await {
        Ok(Some(p)) => p,
        Ok(None) => {
            return error_response(
                StatusCode::NOT_FOUND,
                &format!("quota policy not found: {id}"),
            );
        }
        Err(e) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };

    if !identity.can_manage_scope(&policy.tenant, &policy.namespace) {
        return tenant_forbidden(&policy.namespace, &policy.tenant);
    }

    let now = Utc::now();
    let Some(counter_id) = quota_counter_key(
        &policy.namespace,
        &policy.tenant,
        policy.principal.as_deref(),
        policy.provider.as_deref(),
        &policy.window,
        &now,
    ) else {
        // Corrupt or rejected policy — surface zero usage rather
        // than return an error, so operators can still see the
        // record while they repair it.
        let usage = QuotaUsage {
            tenant: policy.tenant.clone(),
            namespace: policy.namespace.clone(),
            used: 0,
            limit: policy.max_actions,
            remaining: policy.max_actions,
            window: policy.window.clone(),
            resets_at: now,
            overage_behavior: policy.overage_behavior.clone(),
        };
        return (StatusCode::OK, Json(serde_json::json!(usage))).into_response();
    };
    let counter_key = StateKey::new(
        policy.namespace.as_str(),
        policy.tenant.as_str(),
        KeyKind::QuotaUsage,
        &counter_id,
    );

    let current_str = match state_store.get(&counter_key).await {
        Ok(v) => v,
        Err(e) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };
    let used: u64 = current_str.and_then(|s| s.parse().ok()).unwrap_or(0);
    let (_, resets_at) = compute_window_boundaries(&policy.window, &now);

    let usage = QuotaUsage {
        tenant: policy.tenant.clone(),
        namespace: policy.namespace.clone(),
        used,
        limit: policy.max_actions,
        remaining: policy.max_actions.saturating_sub(used),
        window: policy.window.clone(),
        resets_at,
        overage_behavior: policy.overage_behavior.clone(),
    };

    (StatusCode::OK, Json(serde_json::json!(usage))).into_response()
}

/// `POST /v1/quotas/reload` -- re-read the static quotas TOML file
/// and reconcile it against the running gateway + state store.
///
/// Only operates on records carrying the `_source = "toml"` label;
/// API-managed quotas are untouched. The file path is fixed at
/// server startup via `[server.quotas].policies_file`.
#[utoipa::path(
    post,
    path = "/v1/quotas/reload",
    tag = "Quotas",
    summary = "Reload static quotas",
    description = "Re-reads the configured static-quotas TOML file and reconciles its entries against the gateway. Returns counts of upserted, deleted, and skipped entries.",
    responses(
        (status = 200, description = "Reload complete", body = serde_json::Value),
        (status = 400, description = "No policies_file configured", body = ErrorResponse),
        (status = 500, description = "Reload failed", body = ErrorResponse),
    )
)]
pub async fn reload_static_quotas(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
) -> impl IntoResponse {
    // Reconciling the static-quotas file is a global, cross-tenant
    // operation (it can upsert and delete TOML-sourced policies across every
    // tenant), so require a write role rather than letting any authenticated
    // caller trigger it.
    if !identity.role.has_permission(Permission::Dispatch) {
        return error_response(
            StatusCode::FORBIDDEN,
            "reloading static quotas requires admin or operator role",
        );
    }
    let Some(handle) = state.static_quotas.clone() else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "no static quotas file configured ([server.quotas].policies_file is unset)",
        );
    };
    let gw = state.gateway.as_ref();
    let state_store = gw.state_store().clone();

    match crate::quotas_loader::reload_from_file(&handle.path, &state.gateway, &state_store).await {
        Ok(report) => {
            // Wake the file watcher (if any) so it doesn't double-fire
            // immediately after we mutated the file's records.
            handle.nudge.notify_waiters();
            (StatusCode::OK, Json(serde_json::json!(report))).into_response()
        }
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

crate::auth::context::scoped_body!(CreateQuotaRequest);
