//! Scoped inspection and explicit recovery of retained dead letters.
use super::{AppState, schemas::ErrorResponse};
use crate::auth::{identity::CallerIdentity, role::Permission};
use acteon_executor::dlq::recovery::DeadLetterRecoveryError;
use acteon_executor::{DeadLetterSelection, DeadLetterSink};
use axum::{
    Json,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use std::sync::Arc;

mod models;
pub(crate) mod operations;
pub use models::{
    DlqAcknowledgeRequest, DlqClaimRequest, DlqClaimResponse, DlqDiscardRequest, DlqDrainResponse,
    DlqEntry, DlqPageResponse, DlqRecord, DlqResolution, DlqResolveRequest, DlqStatsResponse,
    DlqStatus, DlqTokenRequest, ListDlqParams,
};
pub use operations::{
    acknowledge_entry, claim_entry, discard_entry, get_entry, list_entries, replay_entry,
    resolve_entry,
};

type Reply = super::dispatch::DispatchHttpResponse;

fn selection(identity: &CallerIdentity) -> DeadLetterSelection {
    let operations = identity
        .grants
        .iter()
        .filter(|grant| {
            crate::auth::config::tenant_matches(&grant.tenants, &identity.scope.tenant)
                && grant
                    .namespaces
                    .iter()
                    .any(|name| name == "*" || name == &identity.scope.namespace)
        })
        .flat_map(|grant| {
            grant.providers.iter().flat_map(|provider| {
                grant
                    .actions
                    .iter()
                    .map(move |action| (provider.clone(), action.clone()))
            })
        })
        .collect();
    DeadLetterSelection {
        scope: identity.scope.clone(),
        operations,
    }
}

fn owner(identity: &CallerIdentity) -> String {
    identity.principal.as_ref().map_or_else(
        || serde_json::json!({"method":identity.auth_method,"credential":identity.id}).to_string(),
        |principal| serde_json::json!({"principal":principal}).to_string(),
    )
}

fn error(status: StatusCode, message: &str) -> Reply {
    (
        status,
        Json(serde_json::json!(ErrorResponse {
            error: message.into()
        })),
    )
}

fn recovery_error(error_value: DeadLetterRecoveryError) -> Reply {
    match error_value {
        DeadLetterRecoveryError::NotFound => {
            error(StatusCode::NOT_FOUND, "dead-letter entry not found")
        }
        DeadLetterRecoveryError::Conflict(message) => error(StatusCode::CONFLICT, &message),
        DeadLetterRecoveryError::Invalid(message) => error(StatusCode::BAD_REQUEST, &message),
        DeadLetterRecoveryError::Unsupported => error(
            StatusCode::NOT_IMPLEMENTED,
            "configured dead-letter sink does not support recovery",
        ),
        DeadLetterRecoveryError::Storage(_) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "dead-letter storage unavailable; inspect the retained entry before retrying",
        ),
    }
}

fn recovery_sink(
    state: &AppState,
    identity: &CallerIdentity,
) -> Result<Arc<dyn DeadLetterSink>, Reply> {
    if !identity.role.has_permission(Permission::OperationsManage) {
        return Err(error(
            StatusCode::FORBIDDEN,
            "dead-letter recovery requires operator or admin permission",
        ));
    }
    read_sink(state)
}

fn read_sink(state: &AppState) -> Result<Arc<dyn DeadLetterSink>, Reply> {
    let sink = state
        .gateway
        .dlq_sink()
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "dead-letter queue is not enabled"))?;
    if !sink.supports_recovery() {
        return Err(recovery_error(DeadLetterRecoveryError::Unsupported));
    }
    Ok(sink)
}

#[utoipa::path(get, path = "/v1/dlq/stats", tag = "DLQ", summary = "Get bounded DLQ statistics", description = "Counts unresolved authorized entries in one bounded page. count_is_exact=false means count is a lower bound; follow the entry-list cursor for complete discovery. recoverable=false identifies a disabled or legacy custom sink.", responses((status=200, body=DlqStatsResponse), (status=503, body=ErrorResponse)))]
pub async fn dlq_stats(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
) -> Response {
    let Some(sink) = state.gateway.dlq_sink() else {
        return Json(DlqStatsResponse {
            enabled: false,
            count: 0,
            recoverable: false,
            count_is_exact: true,
        })
        .into_response();
    };
    if !sink.supports_recovery() {
        return Json(DlqStatsResponse {
            enabled: true,
            count: 0,
            recoverable: false,
            count_is_exact: false,
        })
        .into_response();
    }
    match sink.page(&selection(&identity), None, 100).await {
        Ok(page) => Json(DlqStatsResponse {
            enabled: true,
            count: page
                .entries
                .iter()
                .filter(|record| !record.resolved())
                .count(),
            recoverable: true,
            count_is_exact: page.next_cursor.is_none(),
        })
        .into_response(),
        Err(err) => recovery_error(err).into_response(),
    }
}

#[utoipa::path(post, path = "/v1/dlq/drain", tag = "DLQ", summary = "Removed destructive DLQ drain", description = "Returns 410 without changing entries. Use GET /v1/dlq/entries, claim, then replay, acknowledge or explicitly discard. Responses lost during inspection no longer remove failed actions.", responses((status=410, body=ErrorResponse)))]
#[allow(clippy::unused_async)]
pub async fn dlq_drain() -> Response {
    error(StatusCode::GONE, "destructive DLQ drain was removed; inspect /v1/dlq/entries and use claim/replay/acknowledge/discard").into_response()
}
