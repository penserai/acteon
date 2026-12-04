//! Data retention policy API endpoints.
//!
//! CRUD operations for per-tenant data retention policies.

use crate::auth::context::{ScopedJson, ScopedQuery};
use std::collections::HashMap;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use acteon_core::RetentionPolicy;
use acteon_state::retention;

mod list;
#[cfg(test)]
mod list_tests;

use super::AppState;
use super::schemas::ErrorResponse;
use crate::auth::identity::CallerIdentity;

// ---------------------------------------------------------------------------
// Request / response types
// ---------------------------------------------------------------------------

/// Request body for creating a retention policy.
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateRetentionRequest {
    /// Namespace this policy applies to.
    #[schema(example = "notifications")]
    #[schema(ignore)]
    pub namespace: String,
    /// Tenant this policy applies to.
    #[schema(example = "tenant-1")]
    #[schema(ignore)]
    pub tenant: String,
    /// Override for the global audit TTL (seconds).
    #[serde(default)]
    pub audit_ttl_seconds: Option<u64>,
    /// TTL for completed chain state records (seconds).
    #[serde(default)]
    pub state_ttl_seconds: Option<u64>,
    /// TTL for resolved event state records (seconds).
    #[serde(default)]
    pub event_ttl_seconds: Option<u64>,
    /// Independent timeline subsystem retention in seconds.
    #[serde(default)]
    pub timeline_ttl_seconds: Option<u64>,
    /// Independent timeline subsystem retention in seconds.
    #[serde(default)]
    pub cdc_ledger_ttl_seconds: Option<u64>,
    /// Independent timeline subsystem retention in seconds.
    #[serde(default)]
    pub cdc_archive_ttl_seconds: Option<u64>,
    /// When `true`, audit records never expire (compliance hold).
    #[serde(default)]
    pub compliance_hold: bool,
    /// Optional human-readable description.
    #[serde(default)]
    pub description: Option<String>,
    /// Arbitrary key-value labels.
    #[serde(default)]
    pub labels: HashMap<String, String>,
}

/// Request body for updating a retention policy.
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateRetentionRequest {
    /// Updated enabled state.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Updated audit TTL (seconds).
    #[serde(default)]
    pub audit_ttl_seconds: Option<u64>,
    /// Updated state TTL (seconds).
    #[serde(default)]
    pub state_ttl_seconds: Option<u64>,
    /// Updated event TTL (seconds).
    #[serde(default)]
    pub event_ttl_seconds: Option<u64>,
    /// Independent timeline subsystem retention in seconds.
    #[serde(default)]
    pub timeline_ttl_seconds: Option<u64>,
    /// Independent timeline subsystem retention in seconds.
    #[serde(default)]
    pub cdc_ledger_ttl_seconds: Option<u64>,
    /// Independent timeline subsystem retention in seconds.
    #[serde(default)]
    pub cdc_archive_ttl_seconds: Option<u64>,
    /// Updated compliance hold flag.
    #[serde(default)]
    pub compliance_hold: Option<bool>,
    /// Updated description.
    #[serde(default)]
    pub description: Option<String>,
    /// Updated labels.
    #[serde(default)]
    pub labels: Option<HashMap<String, String>>,
}

/// Full retention policy response.
#[derive(Debug, Serialize, ToSchema)]
pub struct RetentionResponse {
    /// Unique policy ID.
    pub id: String,
    /// Namespace.
    pub namespace: String,
    /// Tenant.
    pub tenant: String,
    /// Whether this policy is active.
    pub enabled: bool,
    /// Audit TTL override (seconds).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audit_ttl_seconds: Option<u64>,
    /// State TTL (seconds).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state_ttl_seconds: Option<u64>,
    /// Event TTL (seconds).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_ttl_seconds: Option<u64>,
    /// Independent timeline subsystem retention in seconds.
    #[serde(default)]
    pub timeline_ttl_seconds: Option<u64>,
    /// Independent timeline subsystem retention in seconds.
    #[serde(default)]
    pub cdc_ledger_ttl_seconds: Option<u64>,
    /// Independent timeline subsystem retention in seconds.
    #[serde(default)]
    pub cdc_archive_ttl_seconds: Option<u64>,
    /// Compliance hold flag.
    pub compliance_hold: bool,
    /// When the policy was created.
    pub created_at: DateTime<Utc>,
    /// When the policy was last updated.
    pub updated_at: DateTime<Utc>,
    /// Optional description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Arbitrary labels.
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub labels: HashMap<String, String>,
}

/// Response for listing retention policies.
#[derive(Debug, Serialize, ToSchema)]
pub struct ListRetentionResponse {
    /// List of retention policies.
    pub policies: Vec<RetentionResponse>,
    /// Total count of results returned.
    pub count: usize,
    /// Continue even if policies is empty. Null means traversal is complete.
    pub next_cursor: Option<String>,
    /// Candidates examined in this request (not the global result count).
    pub examined: usize,
    /// Discovery is rebuilding; empty pages may still have a continuation.
    pub index_migration: bool,
}

/// Query parameters for listing retention policies.
#[derive(Debug, Deserialize, IntoParams)]
pub struct ListRetentionParams {
    /// Namespace supplied by authenticated context.
    #[serde(default)]
    #[param(ignore)]
    pub namespace: Option<String>,
    /// Tenant supplied by authenticated context.
    #[serde(default)]
    #[param(ignore)]
    pub tenant: Option<String>,
    /// Maximum candidates per page, 1..=100 (default: 100).
    #[serde(default = "default_limit")]
    pub limit: usize,
    /// Results to skip across bounded pages. Keep unchanged with a cursor.
    #[serde(default)]
    pub offset: usize,
    /// Opaque continuation. Keep limit and offset unchanged between pages.
    #[serde(default)]
    pub cursor: Option<String>,
}

fn default_limit() -> usize {
    100
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Build a [`RetentionResponse`] from a [`RetentionPolicy`].
fn policy_to_response(policy: &RetentionPolicy) -> RetentionResponse {
    RetentionResponse {
        id: policy.id.clone(),
        namespace: policy.namespace.clone(),
        tenant: policy.tenant.clone(),
        enabled: policy.enabled,
        audit_ttl_seconds: policy.audit_ttl_seconds,
        state_ttl_seconds: policy.state_ttl_seconds,
        event_ttl_seconds: policy.event_ttl_seconds,
        timeline_ttl_seconds: policy.timeline_ttl_seconds,
        cdc_ledger_ttl_seconds: policy.cdc_ledger_ttl_seconds,
        cdc_archive_ttl_seconds: policy.cdc_archive_ttl_seconds,
        compliance_hold: policy.compliance_hold,
        created_at: policy.created_at,
        updated_at: policy.updated_at,
        description: policy.description.clone(),
        labels: policy.labels.clone(),
    }
}

async fn load_retention(
    state_store: &dyn acteon_state::StateStore,
    id: &str,
) -> Result<Option<RetentionPolicy>, String> {
    retention::load(state_store, id)
        .await
        .map(|observed| observed.map(|record| record.value().clone()))
        .map_err(|error| error.to_string())
}

fn mutation_error(error: &retention::RetentionError) -> axum::response::Response {
    let status = match error {
        retention::RetentionError::Conflict(_) => StatusCode::CONFLICT,
        retention::RetentionError::Invalid(_) => StatusCode::BAD_REQUEST,
        retention::RetentionError::Store(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    error_response(status, &error.to_string())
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

/// `POST /v1/retention` -- create a retention policy.
#[utoipa::path(
    post,
    path = "/v1/retention",
    tag = "Retention",
    summary = "Create a retention policy",
    description = "Creates a new per-tenant data retention policy.",
    request_body(content = CreateRetentionRequest, description = "Retention policy definition"),
    responses(
        (status = 201, description = "Retention policy created", body = RetentionResponse),
        (status = 400, description = "Invalid retention scope or duration", body = ErrorResponse),
        (status = 409, description = "A retention policy already exists for this namespace:tenant", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    )
)]
pub async fn create_retention(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    ScopedJson(req): ScopedJson<CreateRetentionRequest>,
) -> impl IntoResponse {
    if !identity.can_manage_scope(&req.tenant, &req.namespace) {
        return tenant_forbidden(&req.namespace, &req.tenant);
    }
    let gw = state.gateway.as_ref();
    let state_store = gw.state_store();

    let now = Utc::now();
    let id = uuid::Uuid::new_v4().to_string();

    let policy = RetentionPolicy {
        timeline_ttl_seconds: req.timeline_ttl_seconds,
        cdc_ledger_ttl_seconds: req.cdc_ledger_ttl_seconds,
        cdc_archive_ttl_seconds: req.cdc_archive_ttl_seconds,
        id: id.clone(),
        namespace: req.namespace.clone(),
        tenant: req.tenant.clone(),
        enabled: true,
        audit_ttl_seconds: req.audit_ttl_seconds,
        state_ttl_seconds: req.state_ttl_seconds,
        event_ttl_seconds: req.event_ttl_seconds,
        compliance_hold: req.compliance_hold,
        created_at: now,
        updated_at: now,
        description: req.description,
        labels: req.labels,
    };

    if let Err(error) = retention::create(state_store.as_ref(), &policy).await {
        return mutation_error(&error);
    }

    let resp = policy_to_response(&policy);
    (StatusCode::CREATED, Json(serde_json::json!(resp))).into_response()
}

/// `GET /v1/retention` -- list retention policies.
#[utoipa::path(
    get,
    path = "/v1/retention",
    tag = "Retention",
    summary = "List retention policies",
    description = "Returns one bounded page within the credential scope. Follow next_cursor even when policies is empty. count is this page only; migration may examine legacy global candidates. Keep limit and offset unchanged across pages.",
    params(ListRetentionParams),
    responses(
        (status = 200, description = "Retention policy list", body = ListRetentionResponse),
        (status = 400, description = "Invalid or mismatched cursor or limit", body = ErrorResponse),
        (status = 403, description = "Scope not authorized", body = ErrorResponse),
        (status = 503, description = "Bounded discovery unavailable", body = ErrorResponse),
    )
)]
pub async fn list_retention(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    ScopedQuery(params): ScopedQuery<ListRetentionParams>,
) -> impl IntoResponse {
    match list::page(state.gateway.state_store().as_ref(), &identity, &params).await {
        Ok(page) => (StatusCode::OK, Json(page)).into_response(),
        Err(response) => response,
    }
}

/// `GET /v1/retention/{id}` -- get a single retention policy.
#[utoipa::path(
    get,
    path = "/v1/retention/{id}",
    tag = "Retention",
    summary = "Get retention policy details",
    description = "Returns the full details of a retention policy.",
    params(("id" = String, Path, description = "Retention policy ID")),
    responses(
        (status = 200, description = "Retention policy details", body = RetentionResponse),
        (status = 404, description = "Not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    )
)]
pub async fn get_retention(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let gw = state.gateway.as_ref();
    let state_store = gw.state_store();

    match load_retention(state_store.as_ref(), &id).await {
        Ok(Some(policy)) => {
            if !identity.can_manage_scope(&policy.tenant, &policy.namespace) {
                return tenant_forbidden(&policy.namespace, &policy.tenant);
            }
            (
                StatusCode::OK,
                Json(serde_json::json!(policy_to_response(&policy))),
            )
                .into_response()
        }
        Ok(None) => error_response(
            StatusCode::NOT_FOUND,
            &format!("retention policy not found: {id}"),
        ),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

/// `PUT /v1/retention/{id}` -- update a retention policy.
#[utoipa::path(
    put,
    path = "/v1/retention/{id}",
    tag = "Retention",
    summary = "Update a retention policy",
    description = "Updates fields of an existing retention policy.",
    params(("id" = String, Path, description = "Retention policy ID")),
    request_body(content = UpdateRetentionRequest, description = "Fields to update"),
    responses(
        (status = 200, description = "Updated retention policy", body = RetentionResponse),
        (status = 400, description = "Invalid retention duration", body = ErrorResponse),
        (status = 404, description = "Not found", body = ErrorResponse),
        (status = 409, description = "Concurrent mutation or conflicting legacy scope", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    )
)]
pub async fn update_retention(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    Path(id): Path<String>,
    Json(req): Json<UpdateRetentionRequest>,
) -> impl IntoResponse {
    let gw = state.gateway.as_ref();
    let state_store = gw.state_store();

    for _ in 0..8 {
        let observed = match retention::load(state_store.as_ref(), &id).await {
            Ok(Some(record)) => record,
            Ok(None) => {
                return error_response(
                    StatusCode::NOT_FOUND,
                    &format!("retention policy not found: {id}"),
                );
            }
            Err(error) => return mutation_error(&error),
        };
        let mut policy = observed.value().clone();
        if !identity.can_manage_scope(&policy.tenant, &policy.namespace) {
            return tenant_forbidden(&policy.namespace, &policy.tenant);
        }
        req.apply(&mut policy);
        match retention::replace_observed(state_store.as_ref(), &observed, &policy).await {
            Ok(true) => {
                return (
                    StatusCode::OK,
                    Json(serde_json::json!(policy_to_response(&policy))),
                )
                    .into_response();
            }
            Ok(false) => {}
            Err(error) => return mutation_error(&error),
        }
    }
    error_response(
        StatusCode::CONFLICT,
        "retention policy changed repeatedly; retry the request",
    )
}

impl UpdateRetentionRequest {
    fn apply(&self, policy: &mut RetentionPolicy) {
        if let Some(enabled) = self.enabled {
            policy.enabled = enabled;
        }
        if self.audit_ttl_seconds.is_some() {
            policy.audit_ttl_seconds = self.audit_ttl_seconds;
        }
        if self.state_ttl_seconds.is_some() {
            policy.state_ttl_seconds = self.state_ttl_seconds;
        }
        if self.timeline_ttl_seconds.is_some() {
            policy.timeline_ttl_seconds = self.timeline_ttl_seconds;
        }
        if self.cdc_ledger_ttl_seconds.is_some() {
            policy.cdc_ledger_ttl_seconds = self.cdc_ledger_ttl_seconds;
        }
        if self.cdc_archive_ttl_seconds.is_some() {
            policy.cdc_archive_ttl_seconds = self.cdc_archive_ttl_seconds;
        }
        if self.event_ttl_seconds.is_some() {
            policy.event_ttl_seconds = self.event_ttl_seconds;
        }
        if let Some(hold) = self.compliance_hold {
            policy.compliance_hold = hold;
        }
        if let Some(desc) = &self.description {
            policy.description = Some(desc.clone());
        }
        if let Some(labels) = &self.labels {
            policy.labels.clone_from(labels);
        }
        policy.updated_at = Utc::now();
    }
}

/// `DELETE /v1/retention/{id}` -- delete a retention policy.
#[utoipa::path(
    delete,
    path = "/v1/retention/{id}",
    tag = "Retention",
    summary = "Delete a retention policy",
    description = "Removes the durable policy; subsequent audit decisions observe current scope authority.",
    params(("id" = String, Path, description = "Retention policy ID")),
    responses(
        (status = 204, description = "Retention policy deleted"),
        (status = 404, description = "Not found", body = ErrorResponse),
        (status = 409, description = "Concurrent mutation or conflicting legacy scope", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    )
)]
pub async fn delete_retention(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let gw = state.gateway.as_ref();
    let state_store = gw.state_store();

    for _ in 0..8 {
        let observed = match retention::load(state_store.as_ref(), &id).await {
            Ok(Some(record)) => record,
            Ok(None) => {
                return error_response(
                    StatusCode::NOT_FOUND,
                    &format!("retention policy not found: {id}"),
                );
            }
            Err(error) => return mutation_error(&error),
        };
        let policy = observed.value();
        if !identity.can_manage_scope(&policy.tenant, &policy.namespace) {
            return tenant_forbidden(&policy.namespace, &policy.tenant);
        }
        match retention::delete_observed(state_store.as_ref(), &observed).await {
            Ok(true) => {
                return StatusCode::NO_CONTENT.into_response();
            }
            Ok(false) => {}
            Err(error) => return mutation_error(&error),
        }
    }
    error_response(
        StatusCode::CONFLICT,
        "retention policy changed repeatedly; retry the request",
    )
}

crate::auth::context::scoped_body!(CreateRetentionRequest);
