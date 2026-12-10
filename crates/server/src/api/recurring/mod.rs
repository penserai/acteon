//! Recurring actions API endpoints.
//!
//! CRUD operations and lifecycle management for cron-scheduled recurring actions.

use crate::auth::context::{ScopedJson, ScopedQuery};
use std::collections::HashMap;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use acteon_audit::AuditRecord;
use acteon_core::{
    DEFAULT_MIN_INTERVAL_SECONDS, RecurringAction, RecurringActionTemplate, next_occurrence,
    occurrences_between, outcome_category, validate_cron_expr, validate_min_interval,
    validate_timezone,
};
use acteon_state::{KeyKind, StateKey};

use super::AppState;
use super::schemas::ErrorResponse;
use crate::auth::identity::CallerIdentity;

/// `403 Forbidden` for a caller whose grants don't cover `(namespace, tenant)`.
fn tenant_forbidden(namespace: &str, tenant: &str) -> axum::response::Response {
    error_response(
        StatusCode::FORBIDDEN,
        &format!("forbidden: no grant covers tenant={tenant} namespace={namespace}"),
    )
}

// ---------------------------------------------------------------------------
// Request / response types
// ---------------------------------------------------------------------------

/// Request body for creating a recurring action.
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateRecurringRequest {
    /// Human-readable name for this recurring action.
    #[schema(example = "daily-digest")]
    pub name: Option<String>,
    /// Namespace.
    #[schema(example = "notifications")]
    #[schema(ignore)]
    pub namespace: String,
    /// Tenant.
    #[schema(example = "tenant-1")]
    #[schema(ignore)]
    pub tenant: String,
    /// Target provider.
    #[schema(example = "email")]
    pub provider: String,
    /// Action type discriminator.
    #[schema(example = "send_digest")]
    pub action_type: String,
    /// JSON payload for the provider.
    #[schema(value_type = Object)]
    pub payload: serde_json::Value,
    /// Optional metadata labels merged into each dispatched action.
    #[serde(default)]
    pub metadata: HashMap<String, String>,
    /// Cron expression (standard 5-field).
    #[schema(example = "0 9 * * MON-FRI")]
    pub cron_expression: String,
    /// IANA timezone for the cron expression. Defaults to `"UTC"`.
    #[schema(example = "US/Eastern")]
    #[serde(default)]
    pub timezone: Option<String>,
    /// Optional end date (ISO 8601). The recurring action is auto-disabled after this.
    #[serde(default)]
    pub end_date: Option<DateTime<Utc>>,
    /// Optional maximum number of executions before auto-disabling.
    #[serde(default)]
    pub max_executions: Option<u64>,
    /// Human-readable description.
    #[serde(default)]
    pub description: Option<String>,
    /// Optional dedup key template. Supports `{{recurring_id}}` and
    /// `{{execution_time}}` placeholders.
    #[serde(default)]
    pub dedup_key: Option<String>,
    /// Arbitrary key-value labels.
    #[serde(default)]
    pub labels: HashMap<String, String>,
    /// Overlap policy: what to do when a new occurrence fires while the
    /// chain execution from the previous occurrence is still running
    /// (`allow_all` (default) | `skip` | `cancel_other`).
    #[serde(default)]
    pub overlap_policy: Option<acteon_core::OverlapPolicy>,
}

/// Request body for updating a recurring action.
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateRecurringRequest {
    /// Namespace (required for key lookup).
    #[schema(example = "notifications")]
    #[schema(ignore)]
    pub namespace: String,
    /// Tenant (required for key lookup).
    #[schema(example = "tenant-1")]
    #[schema(ignore)]
    pub tenant: String,
    /// Updated name.
    #[serde(default)]
    pub name: Option<String>,
    /// Updated payload.
    #[serde(default)]
    #[schema(value_type = Option<Object>)]
    pub payload: Option<serde_json::Value>,
    /// Updated metadata.
    #[serde(default)]
    pub metadata: Option<HashMap<String, String>>,
    /// Updated cron expression.
    #[serde(default)]
    pub cron_expression: Option<String>,
    /// Updated timezone.
    #[serde(default)]
    pub timezone: Option<String>,
    /// Updated end date.
    #[serde(default)]
    pub end_date: Option<DateTime<Utc>>,
    /// Updated maximum executions.
    #[serde(default)]
    pub max_executions: Option<u64>,
    /// Updated description.
    #[serde(default)]
    pub description: Option<String>,
    /// Updated dedup key template.
    #[serde(default)]
    pub dedup_key: Option<String>,
    /// Updated labels.
    #[serde(default)]
    pub labels: Option<HashMap<String, String>>,
}

/// Namespace/tenant query parameters for recurring action endpoints.
#[derive(Debug, Deserialize, IntoParams)]
pub struct RecurringNamespaceParams {
    /// Namespace.
    #[param(ignore)]
    pub namespace: String,
    /// Tenant.
    #[param(ignore)]
    pub tenant: String,
}

/// Query parameters for listing recurring actions.
#[derive(Debug, Deserialize, IntoParams)]
pub struct ListRecurringParams {
    /// Namespace.
    #[param(ignore)]
    pub namespace: String,
    /// Tenant.
    #[param(ignore)]
    pub tenant: String,
    /// Optional status filter: `"active"`, `"paused"`.
    #[serde(default)]
    pub status: Option<String>,
    /// Maximum number of results (1..=100; default: 100).
    #[serde(default = "default_limit")]
    pub limit: usize,
    /// Number of results to skip across pages (default: 0).
    #[serde(default)]
    pub offset: usize,
    /// Opaque continuation; preserve the original filter, limit, and offset.
    #[serde(default)]
    pub cursor: Option<String>,
}

fn default_limit() -> usize {
    100
}

/// Summary of a recurring action for list responses.
#[derive(Debug, Serialize, ToSchema)]
pub struct RecurringSummary {
    /// Unique recurring action ID.
    pub id: String,
    /// Namespace.
    pub namespace: String,
    /// Tenant.
    pub tenant: String,
    /// Cron expression.
    pub cron_expr: String,
    /// IANA timezone.
    pub timezone: String,
    /// Whether the action is currently enabled.
    pub enabled: bool,
    /// Target provider.
    pub provider: String,
    /// Action type.
    pub action_type: String,
    /// Next scheduled execution time.
    pub next_execution_at: Option<DateTime<Utc>>,
    /// Total execution count.
    pub execution_count: u64,
    /// Optional description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// When the recurring action was created.
    pub created_at: DateTime<Utc>,
}

/// Response for listing recurring actions.
#[derive(Debug, Serialize, ToSchema)]
pub struct ListRecurringResponse {
    /// List of recurring action summaries.
    pub recurring_actions: Vec<RecurringSummary>,
    /// Number of results in this page.
    pub count: usize,
    /// Continue even when this page is empty.
    pub next_cursor: Option<String>,
    /// Storage candidates examined within this request's bounded budget.
    pub examined: usize,
    /// Whether discovery is advancing legacy index migration.
    pub index_migration: bool,
}

/// Full detail response for a single recurring action.
#[derive(Debug, Serialize, ToSchema)]
pub struct RecurringDetailResponse {
    /// Unique recurring action ID.
    pub id: String,
    /// Namespace.
    pub namespace: String,
    /// Tenant.
    pub tenant: String,
    /// Cron expression.
    pub cron_expr: String,
    /// IANA timezone.
    pub timezone: String,
    /// Whether the action is currently enabled.
    pub enabled: bool,
    /// Target provider.
    pub provider: String,
    /// Action type.
    pub action_type: String,
    /// JSON payload template.
    #[schema(value_type = Object)]
    pub payload: serde_json::Value,
    /// Metadata labels.
    pub metadata: HashMap<String, String>,
    /// Optional dedup key template.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dedup_key: Option<String>,
    /// Next scheduled execution time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_execution_at: Option<DateTime<Utc>>,
    /// Most recent execution time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_executed_at: Option<DateTime<Utc>>,
    /// Optional end date.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ends_at: Option<DateTime<Utc>>,
    /// Optional maximum number of executions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_executions: Option<u64>,
    /// Total execution count.
    pub execution_count: u64,
    /// Optional description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Arbitrary labels.
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub labels: HashMap<String, String>,
    /// When the recurring action was created.
    pub created_at: DateTime<Utc>,
    /// When the recurring action was last updated.
    pub updated_at: DateTime<Utc>,
}

/// Response returned after creating a recurring action.
#[derive(Debug, Serialize, ToSchema)]
pub struct CreateRecurringResponse {
    /// Assigned recurring action ID.
    pub id: String,
    /// Name (if provided).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// First scheduled execution time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_execution_at: Option<DateTime<Utc>>,
    /// Status: `"active"`.
    pub status: String,
}

/// Request body for pause/resume lifecycle operations.
#[derive(Debug, Deserialize, ToSchema)]
pub struct RecurringLifecycleRequest {
    /// Namespace.
    #[schema(example = "notifications")]
    #[schema(ignore)]
    pub namespace: String,
    /// Tenant.
    #[schema(example = "tenant-1")]
    #[schema(ignore)]
    pub tenant: String,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn recurring_to_detail(rec: &RecurringAction) -> RecurringDetailResponse {
    RecurringDetailResponse {
        id: rec.id.clone(),
        namespace: rec.namespace.clone(),
        tenant: rec.tenant.clone(),
        cron_expr: rec.cron_expr.clone(),
        timezone: rec.timezone.clone(),
        enabled: rec.enabled,
        provider: rec.action_template.provider.clone(),
        action_type: rec.action_template.action_type.clone(),
        payload: rec.action_template.payload.clone(),
        metadata: rec.action_template.metadata.clone(),
        dedup_key: rec.action_template.dedup_key.clone(),
        next_execution_at: rec.next_execution_at,
        last_executed_at: rec.last_executed_at,
        ends_at: rec.ends_at,
        max_executions: rec.max_executions,
        execution_count: rec.execution_count,
        description: rec.description.clone(),
        labels: rec.labels.clone(),
        created_at: rec.created_at,
        updated_at: rec.updated_at,
    }
}

fn recurring_to_summary(rec: &RecurringAction) -> RecurringSummary {
    RecurringSummary {
        id: rec.id.clone(),
        namespace: rec.namespace.clone(),
        tenant: rec.tenant.clone(),
        cron_expr: rec.cron_expr.clone(),
        timezone: rec.timezone.clone(),
        enabled: rec.enabled,
        provider: rec.action_template.provider.clone(),
        action_type: rec.action_template.action_type.clone(),
        next_execution_at: rec.next_execution_at,
        execution_count: rec.execution_count,
        description: rec.description.clone(),
        created_at: rec.created_at,
    }
}

/// Load a [`RecurringAction`] from the state store by ID.
///
/// If a `payload_encryptor` is provided, the stored value is decrypted before
/// deserialization (backward-compatible with unencrypted records).
async fn load_recurring(
    state_store: &dyn acteon_state::StateStore,
    namespace: &str,
    tenant: &str,
    id: &str,
    encryptor: Option<&acteon_crypto::PayloadEncryptor>,
) -> Result<Option<RecurringAction>, String> {
    let key = StateKey::new(namespace, tenant, KeyKind::RecurringAction, id);
    match state_store.get(&key).await {
        Ok(Some(raw)) => {
            let data = if let Some(enc) = encryptor {
                enc.decrypt_str(&raw)
                    .map_err(|e| format!("recurring action decryption failed: {e}"))?
            } else {
                raw
            };
            serde_json::from_str::<RecurringAction>(&data)
                .map(Some)
                .map_err(|e| format!("corrupt recurring action data: {e}"))
        }
        Ok(None) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// Persist a [`RecurringAction`] to the state store.
///
/// If a `payload_encryptor` is provided, the serialized value is encrypted
/// before storage.
async fn save_recurring(
    state_store: &dyn acteon_state::StateStore,
    rec: &RecurringAction,
    encryptor: Option<&acteon_crypto::PayloadEncryptor>,
) -> Result<(), String> {
    let key = StateKey::new(
        rec.namespace.as_str(),
        rec.tenant.as_str(),
        KeyKind::RecurringAction,
        &rec.id,
    );
    let data = serde_json::to_string(rec).map_err(|e| format!("serialization error: {e}"))?;
    let data = if let Some(enc) = encryptor {
        enc.encrypt_str(&data)
            .map_err(|e| format!("recurring action encryption failed: {e}"))?
    } else {
        data
    };
    state_store
        .set(&key, &data, None)
        .await
        .map_err(|e| e.to_string())
}

/// Index a recurring action in the pending timeout index so the background
/// processor picks it up at the right time.
async fn index_pending(
    state_store: &dyn acteon_state::StateStore,
    rec: &RecurringAction,
) -> Result<(), String> {
    if let Some(next) = rec.next_execution_at {
        let pending_key = StateKey::new(
            rec.namespace.as_str(),
            rec.tenant.as_str(),
            KeyKind::PendingRecurring,
            &rec.id,
        );
        // Delegates to the shared helper so the durable `recurring_active`
        // counter stays in sync (issue #118).
        acteon_state::set_pending_recurring(state_store, &pending_key, next.timestamp_millis())
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Remove a recurring action from the pending timeout index.
async fn remove_pending(
    state_store: &dyn acteon_state::StateStore,
    namespace: &str,
    tenant: &str,
    id: &str,
) -> Result<(), String> {
    let pending_key = StateKey::new(namespace, tenant, KeyKind::PendingRecurring, id);
    // Best-effort removal; ignore errors if the key doesn't exist. Keeps the
    // durable `recurring_active` counter in sync (issue #118).
    let _ = acteon_state::remove_pending_recurring(state_store, &pending_key).await;
    Ok(())
}

fn build_audit_record(
    recurring: &RecurringAction,
    operation: &str,
    caller_id: &str,
) -> AuditRecord {
    let now = Utc::now();
    let metadata = serde_json::json!({
        "recurring_id": recurring.id
    });

    AuditRecord {
        id: Uuid::now_v7().to_string(),
        action_id: Uuid::new_v4().to_string(), // New unique ID for this audit event
        chain_id: None,
        namespace: recurring.namespace.clone(),
        tenant: recurring.tenant.clone(),
        provider: "system".to_string(),
        action_type: format!("recurring.{operation}"),
        verdict: "allow".to_string(),
        matched_rule: None,
        outcome: "executed".to_string(),
        action_payload: Some(serde_json::to_value(recurring).unwrap_or_default()),
        verdict_details: serde_json::json!({}),
        outcome_details: serde_json::json!({}),
        metadata,
        dispatched_at: now,
        completed_at: now,
        duration_ms: 0,
        expires_at: None, // Use default TTL from config if needed, or let backend handle it
        caller_id: caller_id.to_string(),
        auth_method: "unknown".to_string(),
        record_hash: None,
        previous_hash: None,
        sequence_number: None,
        attachment_metadata: Vec::new(),
        signature: None,
        signer_id: None,
        kid: None,
        canonical_hash: None,
    }
}

// ---------------------------------------------------------------------------
// Response helpers
// ---------------------------------------------------------------------------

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

// ---------------------------------------------------------------------------
// Validation helpers
// ---------------------------------------------------------------------------

/// Parsed and validated cron input ready for use.
struct ValidatedCronInput {
    cron: croner::Cron,
    tz: chrono_tz::Tz,
    tz_str: String,
}

/// Validates cron expression, timezone, and minimum interval. Returns the
/// parsed cron and timezone on success.
fn validate_cron_input(
    cron_expression: &str,
    timezone: Option<&str>,
) -> Result<ValidatedCronInput, Box<axum::response::Response>> {
    let cron = validate_cron_expr(cron_expression)
        .map_err(|e| Box::new(error_response(StatusCode::BAD_REQUEST, &e.to_string())))?;

    let tz_str = timezone.unwrap_or("UTC");
    let tz = validate_timezone(tz_str)
        .map_err(|e| Box::new(error_response(StatusCode::BAD_REQUEST, &e.to_string())))?;

    validate_min_interval(&cron, tz, DEFAULT_MIN_INTERVAL_SECONDS)
        .map_err(|e| Box::new(error_response(StatusCode::BAD_REQUEST, &e.to_string())))?;

    Ok(ValidatedCronInput {
        cron,
        tz,
        tz_str: tz_str.to_owned(),
    })
}

mod crud;
mod lifecycle;

pub use crud::*;
pub use lifecycle::*;
