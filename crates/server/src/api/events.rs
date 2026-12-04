//! Event state API endpoints.
//!
//! Provides endpoints for querying and managing event lifecycle states.

use crate::auth::context::{ScopedJson, ScopedQuery};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use acteon_state::{KeyKind, StateKey};

use crate::auth::identity::CallerIdentity;
use crate::auth::role::Permission;
use crate::error::ServerError;

use super::AppState;
use super::schemas::ErrorResponse;

/// Response for getting an event's state.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EventStateResponse {
    /// The event fingerprint.
    #[schema(example = "abc123")]
    pub fingerprint: String,
    /// Current state of the event.
    #[schema(example = "open")]
    pub state: String,
    /// The action type that created this event.
    #[schema(example = "alert")]
    pub action_type: Option<String>,
    /// When the state was last updated.
    #[schema(example = "2024-01-15T10:30:00Z")]
    pub updated_at: Option<String>,
}

/// Request body for transitioning an event to a new state.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct TransitionRequest {
    /// The target state to transition to.
    #[schema(example = "investigating")]
    pub to: String,
    /// Namespace for the event.
    #[schema(example = "notifications")]
    #[schema(ignore)]
    pub namespace: String,
    /// Tenant for the event.
    #[schema(example = "tenant-1")]
    #[schema(ignore)]
    pub tenant: String,
}

/// Response after transitioning an event.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct TransitionResponse {
    /// The event fingerprint.
    #[schema(example = "abc123")]
    pub fingerprint: String,
    /// The previous state.
    #[schema(example = "open")]
    pub previous_state: String,
    /// The new state.
    #[schema(example = "investigating")]
    pub new_state: String,
    /// Whether the transition triggered a notification.
    #[schema(example = true)]
    pub notify: bool,
}

/// Query parameters for listing events.
#[derive(Debug, Deserialize, ToSchema)]
pub struct EventQueryParams {
    /// Filter by namespace.
    #[schema(ignore)]
    pub namespace: String,
    /// Filter by tenant.
    #[schema(ignore)]
    pub tenant: String,
    /// Filter by state (e.g., "open", "closed").
    pub status: Option<String>,
    /// Maximum number of results to return.
    #[serde(default = "default_limit")]
    pub limit: usize,
    /// Opaque continuation; preserve the original limit and status.
    #[serde(default)]
    pub cursor: Option<String>,
}

fn default_limit() -> usize {
    100
}

/// Response for listing events.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ListEventsResponse {
    /// List of events.
    pub events: Vec<EventStateResponse>,
    /// Total number of events returned.
    #[schema(example = 10)]
    pub count: usize,
    /// Continue even when this page is empty.
    #[serde(default)]
    pub next_cursor: Option<String>,
    /// Candidate records examined in this page.
    #[serde(default)]
    pub examined: usize,
    /// Whether this page advances legacy backend index migration.
    #[serde(default)]
    pub index_migration: bool,
}

/// `GET /v1/events` -- list events, optionally filtered by status.
#[utoipa::path(
    get,
    path = "/v1/events",
    tag = "Events",
    summary = "List events",
    description = "Lists one bounded event page in the authenticated scope. Follow next_cursor even when empty, preserving status and limit.",
    params(
        ("status" = Option<String>, description = "Filter by status (e.g., 'open', 'closed')"),
        ("limit" = Option<usize>, description = "Maximum results per page (1..=100; default: 100)"),
        ("cursor" = Option<String>, description = "Opaque continuation; preserve status and limit"),
    ),
    responses(
        (status = 200, description = "List of events", body = ListEventsResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 403, description = "Forbidden", body = ErrorResponse),
        (status = 400, description = "Invalid pagination query", body = ErrorResponse),
        (status = 503, description = "Discovery unavailable", body = ErrorResponse),
    )
)]
pub async fn list_events(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    ScopedQuery(params): ScopedQuery<EventQueryParams>,
) -> axum::response::Response {
    if !identity.role.has_permission(Permission::AuditRead) {
        return (
            StatusCode::FORBIDDEN,
            Json(ErrorResponse {
                error: "insufficient permissions".into(),
            }),
        )
            .into_response();
    }
    let prefix = format!(
        "{}:{}:{}:",
        identity.scope.namespace,
        identity.scope.tenant,
        KeyKind::EventState
    );
    let page = match super::catalog_page::scoped_page(
        state.gateway.state_store().as_ref(),
        &identity,
        super::catalog_page::CatalogQuery {
            kind: KeyKind::EventState,
            limit: params.limit,
            offset: 0,
            cursor: params.cursor.as_deref(),
            filters: serde_json::json!([params.status]),
        },
        |key, raw| event_from_row(&prefix, key, raw),
        |event| {
            params
                .status
                .as_ref()
                .is_none_or(|status| event.state == *status)
        },
    )
    .await
    {
        Ok(page) => page,
        Err(response) => return response,
    };
    Json(ListEventsResponse {
        count: page.entries.len(),
        events: page.entries,
        next_cursor: page.next_cursor,
        examined: page.examined,
        index_migration: page.index_migration,
    })
    .into_response()
}

fn event_from_row(
    prefix: &str,
    key: &str,
    raw: &str,
) -> Result<EventStateResponse, acteon_state::StateError> {
    let fingerprint = key
        .strip_prefix(prefix)
        .ok_or_else(|| acteon_state::StateError::Backend("foreign event discovery row".into()))?
        .to_owned();
    // Preserve legacy plaintext states alongside JSON event records.
    let parsed: serde_json::Value =
        serde_json::from_str(raw).unwrap_or_else(|_| serde_json::json!({"state":raw}));
    Ok(EventStateResponse {
        fingerprint,
        state: parsed
            .get("state")
            .and_then(|s| s.as_str())
            .unwrap_or("unknown")
            .to_owned(),
        action_type: parsed
            .get("action_type")
            .and_then(|s| s.as_str())
            .map(str::to_owned),
        updated_at: parsed
            .get("updated_at")
            .and_then(|s| s.as_str())
            .map(str::to_owned),
    })
}

/// `GET /v1/events/{fingerprint}` -- get the current state of an event.
#[utoipa::path(
    get,
    path = "/v1/events/{fingerprint}",
    tag = "Events",
    summary = "Get event state",
    description = "Retrieves the current lifecycle state of an event by its fingerprint.",
    params(
        ("fingerprint" = String, Path, description = "Event fingerprint"),
    ),
    responses(
        (status = 200, description = "Event state retrieved", body = EventStateResponse),
        (status = 404, description = "Event not found", body = ErrorResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 403, description = "Forbidden", body = ErrorResponse),
    )
)]
pub async fn get_event(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    Path(fingerprint): Path<String>,
    ScopedQuery(params): ScopedQuery<EventQueryParams>,
) -> Result<impl IntoResponse, ServerError> {
    // Check role permission.
    if !identity.role.has_permission(Permission::AuditRead) {
        return Ok((
            StatusCode::FORBIDDEN,
            Json(serde_json::json!(ErrorResponse {
                error: "insufficient permissions".into(),
            })),
        ));
    }
    if !identity.can_manage_scope(&params.tenant, &params.namespace) {
        return Ok((
            StatusCode::FORBIDDEN,
            Json(serde_json::json!(ErrorResponse {
                error: format!(
                    "forbidden: no grant covers tenant={} namespace={}",
                    params.tenant, params.namespace
                ),
            })),
        ));
    }

    let gw = state.gateway.as_ref();
    let state_store = gw.state_store();

    let state_key = StateKey::new(
        params.namespace.as_str(),
        params.tenant.as_str(),
        KeyKind::EventState,
        &fingerprint,
    );

    match state_store.get(&state_key).await {
        Ok(Some(value)) => {
            let parsed: serde_json::Value =
                serde_json::from_str(&value).unwrap_or(serde_json::json!({"state": value}));

            let response = EventStateResponse {
                fingerprint,
                state: parsed
                    .get("state")
                    .and_then(|s| s.as_str())
                    .unwrap_or("unknown")
                    .to_string(),
                action_type: parsed
                    .get("action_type")
                    .and_then(|s| s.as_str())
                    .map(String::from),
                updated_at: parsed
                    .get("updated_at")
                    .and_then(|s| s.as_str())
                    .map(String::from),
            };

            Ok((StatusCode::OK, Json(serde_json::json!(response))))
        }
        Ok(None) => Ok((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!(ErrorResponse {
                error: format!("event not found: {fingerprint}"),
            })),
        )),
        Err(e) => Ok((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!(ErrorResponse {
                error: e.to_string(),
            })),
        )),
    }
}

/// `PUT /v1/events/{fingerprint}/transition` -- transition an event to a new state.
#[utoipa::path(
    put,
    path = "/v1/events/{fingerprint}/transition",
    tag = "Events",
    summary = "Transition event state",
    description = "Transitions an event to a new lifecycle state.",
    params(
        ("fingerprint" = String, Path, description = "Event fingerprint"),
    ),
    request_body(content = TransitionRequest, description = "Transition details"),
    responses(
        (status = 200, description = "Event transitioned", body = TransitionResponse),
        (status = 400, description = "Invalid transition", body = ErrorResponse),
        (status = 404, description = "Event not found", body = ErrorResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 403, description = "Forbidden", body = ErrorResponse),
    )
)]
pub async fn transition_event(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    Path(fingerprint): Path<String>,
    ScopedJson(request): ScopedJson<TransitionRequest>,
) -> Result<impl IntoResponse, ServerError> {
    // Check role permission.
    if !identity.role.has_permission(Permission::Dispatch) {
        return Ok((
            StatusCode::FORBIDDEN,
            Json(serde_json::json!(ErrorResponse {
                error: "insufficient permissions".into(),
            })),
        ));
    }
    if !identity.can_manage_scope(&request.tenant, &request.namespace) {
        return Ok((
            StatusCode::FORBIDDEN,
            Json(serde_json::json!(ErrorResponse {
                error: format!(
                    "forbidden: no grant covers tenant={} namespace={}",
                    request.tenant, request.namespace
                ),
            })),
        ));
    }

    let gw = state.gateway.as_ref();
    let state_store = gw.state_store();

    let state_key = StateKey::new(
        request.namespace.as_str(),
        request.tenant.as_str(),
        KeyKind::EventState,
        &fingerprint,
    );

    // Get current state
    let current_state = match state_store.get(&state_key).await {
        Ok(Some(value)) => {
            let parsed: serde_json::Value =
                serde_json::from_str(&value).unwrap_or(serde_json::json!({"state": value}));
            parsed
                .get("state")
                .and_then(|s| s.as_str())
                .unwrap_or("unknown")
                .to_string()
        }
        Ok(None) => {
            return Ok((
                StatusCode::NOT_FOUND,
                Json(serde_json::json!(ErrorResponse {
                    error: format!("event not found: {fingerprint}"),
                })),
            ));
        }
        Err(e) => {
            return Ok((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!(ErrorResponse {
                    error: e.to_string(),
                })),
            ));
        }
    };

    // Update state
    let new_state_value = serde_json::json!({
        "state": &request.to,
        "fingerprint": &fingerprint,
        "updated_at": chrono::Utc::now().to_rfc3339(),
    });

    if let Err(e) = state_store
        .set(&state_key, &new_state_value.to_string(), None)
        .await
    {
        return Ok((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!(ErrorResponse {
                error: e.to_string(),
            })),
        ));
    }

    let response = TransitionResponse {
        fingerprint,
        previous_state: current_state,
        new_state: request.to,
        notify: false, // Could be determined by state machine config
    };

    Ok((StatusCode::OK, Json(serde_json::json!(response))))
}

crate::auth::context::scoped_body!(TransitionRequest);
