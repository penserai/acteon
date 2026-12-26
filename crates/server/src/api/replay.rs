//! Action replay API endpoints.
//!
//! Replay actions from the audit trail by reconstructing the original action
//! from the stored payload and dispatching it through the gateway pipeline.

use crate::auth::context::ScopedQuery;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use futures::stream::{self, StreamExt};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use acteon_audit::record::AuditQuery;
use acteon_core::Action;

/// Maximum number of concurrent replay dispatches.
const REPLAY_CONCURRENCY: usize = 32;

use crate::auth::identity::CallerIdentity;
use crate::auth::role::Permission;

use super::AppState;
use super::schemas::ErrorResponse;

/// Result of replaying a single action.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ReplayResult {
    /// The original action ID from the audit record.
    #[schema(example = "550e8400-e29b-41d4-a716-446655440000")]
    pub original_action_id: String,
    /// The new action ID assigned to the replayed action.
    #[schema(example = "661f9511-f30c-52e5-b827-557766551111")]
    pub new_action_id: String,
    /// Whether the replay succeeded.
    #[schema(example = true)]
    pub success: bool,
    /// Error message if the replay failed.
    pub error: Option<String>,
}

/// Summary response for bulk replay operations.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ReplaySummary {
    /// Number of actions successfully replayed.
    #[schema(example = 8)]
    pub replayed: usize,
    /// Number of actions that failed to replay.
    #[schema(example = 1)]
    pub failed: usize,
    /// Number of records skipped (no stored payload).
    #[schema(example = 2)]
    pub skipped: usize,
    /// Per-action results.
    pub results: Vec<ReplayResult>,
}

/// Reconstruct an [`Action`] from an audit record's stored fields.
///
/// Returns `None` if the record has no stored payload (privacy mode was on).
fn reconstruct_action(record: &acteon_audit::AuditRecord) -> Option<Action> {
    let payload = record.action_payload.as_ref()?;

    let mut action = Action::new(
        record.namespace.as_str(),
        record.tenant.as_str(),
        record.provider.as_str(),
        record.action_type.as_str(),
        payload.clone(),
    );

    // Restore metadata and extra Action fields from the audit record.
    if let Some(labels) = record.metadata.as_object() {
        for (k, v) in labels {
            // Skip system-prefixed keys; they are restored as typed fields below.
            if k.starts_with("__") {
                continue;
            }
            // Convert non-string values to their string representation instead
            // of silently dropping them.
            let s = if let Some(s) = v.as_str() {
                s.to_owned()
            } else {
                v.to_string()
            };
            action.metadata.labels.insert(k.clone(), s);
        }

        // Restore extra Action fields stored with __ prefix.
        if let Some(k) = labels.get("__dedup_key").and_then(|v| v.as_str()) {
            action = action.with_dedup_key(k);
        }
        if let Some(f) = labels.get("__fingerprint").and_then(|v| v.as_str()) {
            action = action.with_fingerprint(f);
        }
        if let Some(s) = labels.get("__status").and_then(|v| v.as_str()) {
            action = action.with_status(s);
        }
        if let Some(t) = labels
            .get("__starts_at")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<chrono::DateTime<chrono::Utc>>().ok())
        {
            action = action.with_starts_at(t);
        }
        if let Some(t) = labels
            .get("__ends_at")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<chrono::DateTime<chrono::Utc>>().ok())
        {
            action = action.with_ends_at(t);
        }
    }
    action
        .metadata
        .labels
        .insert("replayed_from".to_owned(), record.action_id.clone());

    Some(action)
}

fn replay_error(
    status: StatusCode,
    error: impl Into<String>,
) -> (StatusCode, Json<serde_json::Value>) {
    (
        status,
        Json(serde_json::json!(ErrorResponse {
            error: error.into(),
        })),
    )
}

/// `POST /v1/audit/{action_id}/replay` -- replay a single action from the audit trail.
#[utoipa::path(
    post,
    path = "/v1/audit/{action_id}/replay",
    tag = "Audit",
    summary = "Replay action by audit action ID",
    description = "Reconstructs the original action from the audit record and dispatches it through the gateway pipeline. The replayed action receives a new ID and includes `replayed_from` metadata pointing to the original.",
    params(
        ("action_id" = String, Path, description = "Original action ID to replay")
    ),
    responses(
        (status = 200, description = "Action replayed", body = ReplayResult),
        (status = 404, description = "Audit record not found or audit not enabled", body = ErrorResponse),
        (status = 422, description = "No stored payload available for replay", body = ErrorResponse)
    )
)]
pub async fn replay_action(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    Path(action_id): Path<String>,
) -> impl IntoResponse {
    // Check role permission (replay requires dispatch permission).
    if !identity.role.has_permission(Permission::Dispatch) {
        return replay_error(
            StatusCode::FORBIDDEN,
            "insufficient permissions: replay requires admin, operator, or executor role",
        );
    }

    if state
        .signature_verifier
        .as_ref()
        .is_some_and(|v| v.reject_unsigned())
    {
        return replay_error(
            StatusCode::BAD_REQUEST,
            "cannot replay unsigned actions while signing.reject_unsigned is enabled",
        );
    }

    let Some(ref audit) = state.audit else {
        return replay_error(StatusCode::NOT_FOUND, "audit is not enabled");
    };

    // Fetch the audit record.
    let record = match audit.get_by_action_id(&action_id).await {
        Ok(Some(r)) => r,
        Ok(None) => {
            return replay_error(
                StatusCode::NOT_FOUND,
                format!("no audit record found for action: {action_id}"),
            );
        }
        Err(e) => return replay_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };

    // Verify the caller has access to this record's tenant/namespace/provider.
    if !identity.is_authorized(
        &record.tenant,
        &record.namespace,
        &record.provider,
        &record.action_type,
    ) {
        return replay_error(StatusCode::FORBIDDEN, "no grant covers this audit record");
    }

    if let Some(ref limiter) = state.rate_limiter
        && limiter.config().tenants.enabled
        && limiter.check_tenant_limit(&record.tenant).await.is_err()
    {
        return replay_error(StatusCode::TOO_MANY_REQUESTS, "tenant rate limit exceeded");
    }

    let Ok(_permit) = state.dispatch_semaphore.try_acquire() else {
        return replay_error(
            StatusCode::TOO_MANY_REQUESTS,
            "dispatch concurrency limit exceeded",
        );
    };

    // Reconstruct the action from the audit record.
    let Some(action) = reconstruct_action(&record) else {
        return replay_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "audit record has no stored payload (privacy mode was enabled)",
        );
    };

    let new_action_id = action.id.to_string();
    let caller = identity.to_caller();
    let gw = state.gateway.as_ref();

    let result = match gw.dispatch(action, Some(&caller)).await {
        Ok(_) => ReplayResult {
            original_action_id: action_id,
            new_action_id,
            success: true,
            error: None,
        },
        Err(e) => ReplayResult {
            original_action_id: action_id,
            new_action_id,
            success: false,
            error: Some(e.to_string()),
        },
    };

    (StatusCode::OK, Json(serde_json::json!(result)))
}

/// Query parameters for bulk replay.
#[derive(Debug, Default, Deserialize)]
pub struct ReplayQuery {
    /// Filter by namespace.
    pub namespace: Option<String>,
    /// Filter by tenant.
    pub tenant: Option<String>,
    /// Filter by provider.
    pub provider: Option<String>,
    /// Filter by action type.
    pub action_type: Option<String>,
    /// Filter by outcome (e.g., `"failed"`, `"suppressed"`).
    pub outcome: Option<String>,
    /// Filter by verdict.
    pub verdict: Option<String>,
    /// Filter by matched rule name.
    pub matched_rule: Option<String>,
    /// Only records dispatched at or after this time (RFC 3339).
    pub from: Option<chrono::DateTime<chrono::Utc>>,
    /// Only records dispatched at or before this time (RFC 3339).
    pub to: Option<chrono::DateTime<chrono::Utc>>,
    /// Maximum number of records to replay (default 50, max 1000).
    pub limit: Option<u32>,
}

/// `POST /v1/audit/replay` -- bulk replay actions from the audit trail.
#[utoipa::path(
    post,
    path = "/v1/audit/replay",
    tag = "Audit",
    summary = "Bulk replay actions from audit trail",
    description = "Queries the audit trail with the given filters and replays each action that has a stored payload. Actions are dispatched through the full gateway pipeline with new IDs.",
    params(
        ("provider" = Option<String>, description = "Filter by provider"),
        ("action_type" = Option<String>, description = "Filter by action type"),
        ("outcome" = Option<String>, description = "Filter by outcome"),
        ("verdict" = Option<String>, description = "Filter by verdict"),
        ("matched_rule" = Option<String>, description = "Filter by matched rule name"),
        ("from" = Option<String>, description = "Start of time range (RFC 3339)"),
        ("to" = Option<String>, description = "End of time range (RFC 3339)"),
        ("limit" = Option<u32>, description = "Max records to replay (default 50, max 1000)"),
    ),
    responses(
        (status = 200, description = "Replay summary", body = ReplaySummary),
        (status = 404, description = "Audit not enabled", body = ErrorResponse)
    )
)]
pub async fn replay_audit(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    ScopedQuery(query): ScopedQuery<ReplayQuery>,
) -> impl IntoResponse {
    // Check role permission.
    if !identity.role.has_permission(Permission::Dispatch) {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!(ErrorResponse {
                error:
                    "insufficient permissions: replay requires admin, operator, or executor role"
                        .into(),
            })),
        );
    }

    if state
        .signature_verifier
        .as_ref()
        .is_some_and(|v| v.reject_unsigned())
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!(ErrorResponse {
                error: "cannot replay unsigned actions while signing.reject_unsigned is enabled"
                    .into(),
            })),
        );
    }

    let Some(ref audit) = state.audit else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!(ErrorResponse {
                error: "audit is not enabled".into(),
            })),
        );
    };

    // Build the audit query from replay parameters. NOTE: tenant scoping is
    // enforced per-record below via `identity.is_authorized(...)` before each
    // dispatch — records outside the caller's grants are skipped, never
    // replayed or returned. That per-record gate (not an up-front tenant
    // filter) is the authorization boundary here, which is why a scoped
    // caller can replay across a hierarchical tenant subtree; do not replace
    // it with `resolve_tenant_filter`, which would over-narrow to exact match.
    let audit_query = AuditQuery {
        namespace: query.namespace,
        tenant: query.tenant,
        provider: query.provider,
        action_type: query.action_type,
        outcome: query.outcome,
        verdict: query.verdict,
        matched_rule: query.matched_rule,
        from: query.from,
        to: query.to,
        limit: Some(query.limit.unwrap_or(50).clamp(1, 1000)),
        ..AuditQuery::default()
    };

    let page = match audit.query(&audit_query).await {
        Ok(p) => p,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!(ErrorResponse {
                    error: e.to_string(),
                })),
            );
        }
    };

    let caller = identity.to_caller();

    // Process replays concurrently with bounded parallelism. Each dispatch
    // captures its own immutable rule snapshot.
    let results: Vec<Option<ReplayResult>> = stream::iter(page.records)
        .map(|record| {
            let state = &state;
            let caller = &caller;
            let identity = &identity;
            async move { replay_single_record(state, identity, caller, &record).await }
        })
        .buffer_unordered(REPLAY_CONCURRENCY)
        .collect()
        .await;

    let summary = summarize_replay_results(results);
    (StatusCode::OK, Json(serde_json::json!(summary)))
}

async fn replay_single_record(
    state: &AppState,
    identity: &CallerIdentity,
    caller: &acteon_core::Caller,
    record: &acteon_audit::AuditRecord,
) -> Option<ReplayResult> {
    if !identity.is_authorized(
        &record.tenant,
        &record.namespace,
        &record.provider,
        &record.action_type,
    ) {
        return None; // skipped
    }

    let action = reconstruct_action(record)?;
    let new_action_id = action.id.to_string();
    if let Some(ref limiter) = state.rate_limiter
        && limiter.config().tenants.enabled
        && limiter.check_tenant_limit(&record.tenant).await.is_err()
    {
        return Some(ReplayResult {
            original_action_id: record.action_id.clone(),
            new_action_id,
            success: false,
            error: Some("tenant rate limit exceeded".into()),
        });
    }
    let Ok(_permit) = state.dispatch_semaphore.try_acquire() else {
        return Some(ReplayResult {
            original_action_id: record.action_id.clone(),
            new_action_id,
            success: false,
            error: Some("dispatch concurrency limit exceeded".into()),
        });
    };
    let result = match state.gateway.as_ref().dispatch(action, Some(caller)).await {
        Ok(_) => ReplayResult {
            original_action_id: record.action_id.clone(),
            new_action_id,
            success: true,
            error: None,
        },
        Err(e) => ReplayResult {
            original_action_id: record.action_id.clone(),
            new_action_id,
            success: false,
            error: Some(e.to_string()),
        },
    };
    Some(result)
}

fn summarize_replay_results(results: Vec<Option<ReplayResult>>) -> ReplaySummary {
    let mut replayed = 0usize;
    let mut failed = 0usize;
    let mut skipped = 0usize;
    let mut replay_results = Vec::new();

    for item in results {
        match item {
            Some(r) if r.success => {
                replayed += 1;
                replay_results.push(r);
            }
            Some(r) => {
                failed += 1;
                replay_results.push(r);
            }
            None => {
                skipped += 1;
            }
        }
    }

    ReplaySummary {
        replayed,
        failed,
        skipped,
        results: replay_results,
    }
}
