//! A2A protocol codecs — JSON-RPC 2.0 + REST binding (Phase 2).
//!
//! This is the external entry point for the A2A Task Engine
//! (`acteon-gateway`'s `task_engine`). Until this module, the engine
//! had no API surface — only the background stale-task reaper reached
//! it. Two transports share one set of method implementations:
//!
//! - **JSON-RPC 2.0** — `POST /a2a`. A2A's
//!   primary transport: one endpoint, the method named in the
//!   envelope. Single requests, batch arrays, and notifications
//!   (requests with no `id` — processed, but not answered) are all
//!   handled per the JSON-RPC 2.0 spec.
//! - **REST binding** (A2A spec §11) — `POST .../v1/message:send`,
//!   `GET .../v1/tasks/{id}`, `POST .../v1/tasks/{id}:cancel`. The
//!   final path segment is matched whole and the `:cancel` verb
//!   suffix split off in-handler, since axum's router matches whole
//!   segments — the URL stays spec-exact.
//!
//! Both transports use the exact context bound to the authenticated credential.
//! A2A itself has no notion of Acteon's multi-tenancy, so the tenant
//! is carried in the URL and authorized against the caller's grants,
//! mirroring the bus API. Request bodies are explicitly capped at
//! [`A2A_MAX_BODY_BYTES`].
//!
//! The official v1 JSON-RPC surface includes finite task methods,
//! `SendStreamingMessage`, `SubscribeToTask`, and push-notification
//! configuration. Streaming responses use SSE while preserving the JSON-RPC
//! request id in every frame.
//!
//! The `A2A-Version` header is negotiated up front — a request that
//! pins an unsupported version is rejected before any work is done.

#![allow(clippy::wildcard_imports)]

use super::{a2a_discovery, a2a_push, a2a_ssrf};
use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use futures::stream::Stream;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::convert::Infallible;
use std::time::Duration;
use tokio::sync::broadcast;

use acteon_core::{Agent, AgentCard, StreamEvent, StreamEventType, Task, TaskMessage, TaskState};
use acteon_gateway::{TaskEngine, TaskEngineError, TaskScope};
use acteon_state::{KeyKind, StateKey};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};

use super::AppState;
use super::schemas::ErrorResponse;
use super::stream::{ConnectionGuard, StreamQuery, make_event_stream};
use crate::auth::identity::CallerIdentity;
use crate::auth::role::Permission;

mod push;
mod rest;
mod rpc;
mod stream;

#[cfg(test)]
mod tests;

pub use rest::{
    TaskGetQuery, a2a_rest_message_send, a2a_rest_task_cancel, a2a_rest_task_get, a2a_task_events,
};
use rpc::to_value;
pub use rpc::{MessageSendParams, a2a_rpc};
pub(crate) use stream::{project_v1_artifact_update, project_v1_status_update};

/// A2A protocol version this server implements. Echoed on every
/// response as the `A2A-Version` header; an inbound `A2A-Version`
/// that names a different version is rejected.
pub const A2A_PROTOCOL_VERSION: &str = "1.0";

/// Header carrying the negotiated A2A protocol version. Compared
/// case-insensitively by `HeaderMap`.
const A2A_VERSION_HEADER: &str = "a2a-version";

/// Strong validator for one authoritative A2A task-row version. The value is
/// opaque to clients; only the target that issued it interprets it.
pub(crate) fn task_cursor(version: u64, history_length: Option<usize>) -> String {
    history_length.map_or_else(
        || format!("\"acteon-task-v1-{version}-full\""),
        |limit| format!("\"acteon-task-v1-{version}-h{limit}\""),
    )
}

/// Hard cap on an A2A request body. A JSON-RPC `message/send` carries
/// a [`TaskMessage`]; legitimate ones are well under this. The cap is
/// applied as an explicit per-route `DefaultBodyLimit` rather than
/// relying on axum's process-wide default, so it stays correct even
/// if that default is later tuned.
pub const A2A_MAX_BODY_BYTES: usize = 2 * 1024 * 1024;

// ---------------------------------------------------------------------
// JSON-RPC 2.0 envelope
// ---------------------------------------------------------------------

/// Outbound JSON-RPC 2.0 response. Exactly one of `result` / `error`
/// is populated.
#[derive(Debug, Serialize)]
struct JsonRpcResponse {
    jsonrpc: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<JsonRpcErrorBody>,
    id: Value,
}

/// JSON-RPC 2.0 error object.
#[derive(Debug, Serialize)]
struct JsonRpcErrorBody {
    code: i64,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<Value>,
}

// Standard JSON-RPC 2.0 error codes.
const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const INTERNAL_ERROR: i64 = -32603;
// A2A-specific error codes (A2A spec §8).
const TASK_NOT_FOUND: i64 = -32001;
const TASK_NOT_CANCELABLE: i64 = -32002;
const PUSH_NOTIFICATION_NOT_SUPPORTED: i64 = -32003;
const UNSUPPORTED_OPERATION: i64 = -32004;
const EXTENDED_AGENT_CARD_NOT_CONFIGURED: i64 = -32007;
// A2A 1.0 canonical version-negotiation error.
const VERSION_NOT_SUPPORTED: i64 = -32009;

// ---------------------------------------------------------------------
// A2A error model
// ---------------------------------------------------------------------

/// A method-level A2A failure. Carries a JSON-RPC error code; the same
/// value drives both the JSON-RPC error object and the REST HTTP
/// status, so the two transports report the same failure consistently.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct A2aError {
    code: i64,
    message: String,
}

impl A2aError {
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn task_not_found(id: &str) -> Self {
        Self::new(TASK_NOT_FOUND, format!("task '{id}' not found"))
    }

    fn task_not_cancelable(id: &str) -> Self {
        Self::new(
            TASK_NOT_CANCELABLE,
            format!("task '{id}' is in a terminal state and cannot be canceled"),
        )
    }

    fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(INVALID_PARAMS, message)
    }

    fn internal(message: impl Into<String>) -> Self {
        Self::new(INTERNAL_ERROR, message)
    }

    fn version_not_supported(got: &str, want: &str) -> Self {
        Self::new(
            VERSION_NOT_SUPPORTED,
            format!("A2A-Version '{got}' is not supported; this server speaks '{want}'"),
        )
    }

    /// HTTP status for the REST binding. JSON-RPC always answers 200
    /// with the error in the body; the REST binding maps the code to
    /// a status.
    fn http_status(&self) -> StatusCode {
        match self.code {
            TASK_NOT_FOUND | METHOD_NOT_FOUND => StatusCode::NOT_FOUND,
            TASK_NOT_CANCELABLE => StatusCode::CONFLICT,
            INVALID_PARAMS
            | INVALID_REQUEST
            | PARSE_ERROR
            | PUSH_NOTIFICATION_NOT_SUPPORTED
            | UNSUPPORTED_OPERATION
            | EXTENDED_AGENT_CARD_NOT_CONFIGURED
            | VERSION_NOT_SUPPORTED => StatusCode::BAD_REQUEST,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    fn to_jsonrpc(&self) -> JsonRpcErrorBody {
        let reason = match self.code {
            TASK_NOT_FOUND => Some("TASK_NOT_FOUND"),
            TASK_NOT_CANCELABLE => Some("TASK_NOT_CANCELABLE"),
            PUSH_NOTIFICATION_NOT_SUPPORTED => Some("PUSH_NOTIFICATION_NOT_SUPPORTED"),
            UNSUPPORTED_OPERATION => Some("UNSUPPORTED_OPERATION"),
            EXTENDED_AGENT_CARD_NOT_CONFIGURED => Some("EXTENDED_AGENT_CARD_NOT_CONFIGURED"),
            VERSION_NOT_SUPPORTED => Some("VERSION_NOT_SUPPORTED"),
            _ => None,
        };
        JsonRpcErrorBody {
            code: self.code,
            message: self.message.clone(),
            data: reason.map(|reason| {
                serde_json::json!([{
                    "@type": "type.googleapis.com/google.rpc.ErrorInfo",
                    "reason": reason,
                    "domain": "a2a-protocol.org",
                }])
            }),
        }
    }
}

impl From<TaskEngineError> for A2aError {
    fn from(e: TaskEngineError) -> Self {
        match e {
            TaskEngineError::NotFound(id) => A2aError::task_not_found(&id),
            TaskEngineError::AlreadyExists(id) => {
                A2aError::invalid_params(format!("task '{id}' already exists"))
            }
            // Client-attributable failures — the message names a task
            // id, a transition, or a structural limit the caller
            // controls, none of it server-internal.
            TaskEngineError::Validation(v) => A2aError::invalid_params(v.to_string()),
            TaskEngineError::PushConfigValidation(v) => A2aError::invalid_params(v.to_string()),
            TaskEngineError::ReferenceCycle { .. }
            | TaskEngineError::ReferenceDepthExceeded { .. }
            | TaskEngineError::ReferenceGraphTooLarge { .. }
            | TaskEngineError::InvalidPauseKind(_)
            | TaskEngineError::Approval(_)
            | TaskEngineError::ChallengeNotFound(_)
            | TaskEngineError::ChallengeMismatch { .. }
            | TaskEngineError::ChallengeKind { .. }
            | TaskEngineError::ChallengeClosed { .. }
            | TaskEngineError::ChallengeExpired(_)
            | TaskEngineError::ChallengeResponseConflict(_)
            | TaskEngineError::ChallengeResponseTaskMismatch
            | TaskEngineError::ChallengeResponseContextMismatch
            | TaskEngineError::ChallengeResponseRole
            | TaskEngineError::AuthorizationChallengeUnbound(_)
            | TaskEngineError::AuthorizationRequirementRequired
            | TaskEngineError::PushConfigIdentityMismatch
            | TaskEngineError::PushConfigAlreadyExists(_)
            | TaskEngineError::PushConfigCapacityExceeded
            | TaskEngineError::PushConfigNotFound(_)
            | TaskEngineError::PushConfigDeliveryInFlight
            | TaskEngineError::PushDeadLetterNotFound(_)
            | TaskEngineError::InvalidPushWorkerId
            | TaskEngineError::InvalidPushLeaseDuration
            | TaskEngineError::InvalidPushRetryTime
            | TaskEngineError::AuthorizationVerifierMismatch { .. }
            | TaskEngineError::AuthorizationEvidenceExpired
            | TaskEngineError::AuthorizationDecisionConflict(_)
            | TaskEngineError::AuthorizationVerification(
                acteon_gateway::TaskAuthorizationVerificationError::Denied,
            ) => A2aError::invalid_params(e.to_string()),
            // Contention is transient and server-side; the retry count
            // is not useful to the caller.
            TaskEngineError::CasExhausted(_) | TaskEngineError::ChallengeCasExhausted(_) => {
                A2aError::internal("the task is under contention; retry the request")
            }
            // State-store and serde failures can carry backend
            // internals — connection strings, SQL, file paths. Log the
            // detail server-side and return an opaque message so it
            // never reaches the caller (CWE-209).
            other @ (TaskEngineError::State(_)
            | TaskEngineError::Audit(_)
            | TaskEngineError::Serde(_)
            | TaskEngineError::UnsupportedRecordVersion(_)
            | TaskEngineError::InvalidDurableRecord(_)
            | TaskEngineError::DeliveryLogFull
            | TaskEngineError::PushDeliveryLeaseLost
            | TaskEngineError::PushDeliverySequenceExhausted
            | TaskEngineError::PushDeliveryAttemptExhausted
            | TaskEngineError::PushDeadLetterCapacityExceeded
            | TaskEngineError::ApprovalConflict(_)
            | TaskEngineError::AuthorizationVerification(
                acteon_gateway::TaskAuthorizationVerificationError::Unavailable
                | acteon_gateway::TaskAuthorizationVerificationError::Invalid(_),
            )) => {
                tracing::error!(error = %other, "a2a task-engine internal error");
                A2aError::internal("internal error")
            }
        }
    }
}

// ---------------------------------------------------------------------

// ---------------------------------------------------------------------
// Shared request plumbing
// ---------------------------------------------------------------------

/// Reject a request that pins an `A2A-Version` this server does not
/// implement. An absent header is accepted — the caller is assumed to
/// speak the current version.
fn negotiate_version(headers: &HeaderMap) -> Result<(), A2aError> {
    if let Some(raw) = headers.get(A2A_VERSION_HEADER) {
        let got = raw.to_str().unwrap_or("");
        if got != A2A_PROTOCOL_VERSION {
            return Err(A2aError::version_not_supported(got, A2A_PROTOCOL_VERSION));
        }
    }
    Ok(())
}

/// Authorize an A2A call: the caller needs the `Dispatch` permission
/// and a grant covering `(tenant, namespace)` for the synthetic `a2a`
/// provider.
fn authorize(
    identity: &CallerIdentity,
    namespace: &str,
    tenant: &str,
) -> Result<(), (StatusCode, Json<ErrorResponse>)> {
    if !identity.role.has_permission(Permission::Dispatch) {
        return Err((
            StatusCode::FORBIDDEN,
            Json(ErrorResponse {
                error: "a2a requires the dispatch permission (admin, operator, or executor role)"
                    .into(),
            }),
        ));
    }
    if !identity.is_authorized(tenant, namespace, "a2a", "rpc") {
        return Err((
            StatusCode::FORBIDDEN,
            Json(ErrorResponse {
                error: format!(
                    "forbidden: no grant covers tenant={tenant}, namespace={namespace}, provider=a2a"
                ),
            }),
        ));
    }
    Ok(())
}

/// A2A methods that drive or mutate task state. A caller whose bound
/// agent has been suspended or banned by an operator is blocked from
/// these (mirroring the bus `is_routable` gate); read methods
/// (`tasks/get`, task events) and discovery stay open so a paused agent
/// can still observe its in-flight work.
fn is_write_method(method: &str) -> bool {
    matches!(
        method,
        "message/send"
            | "tasks/cancel"
            | "tasks/pushNotificationConfig/set"
            | "tasks/pushNotificationConfig/delete"
            | "SendMessage"
            | "SendStreamingMessage"
            | "CancelTask"
            | "CreateTaskPushNotificationConfig"
            | "DeleteTaskPushNotificationConfig"
    )
}

/// Whether a parsed JSON-RPC payload (a single request object or a batch
/// array) contains any write method — i.e. whether the agent-lifecycle
/// gate must run for this request.
fn payload_has_write_method(parsed: &Value) -> bool {
    fn is_write_obj(v: &Value) -> bool {
        v.get("method")
            .and_then(Value::as_str)
            .is_some_and(is_write_method)
    }
    match parsed {
        Value::Array(items) => items.iter().any(is_write_obj),
        other => is_write_obj(other),
    }
}

/// Pure routability decision: the 403 a Suspended/Banned agent must
/// receive, or `None` when the agent's effective state is routable.
/// Mirrors the bus send-path message — it includes the operator's reason
/// when present but never the operator's identity (`admin_set_by`).
fn agent_routability_rejection(
    agent: &Agent,
    namespace: &str,
    tenant: &str,
    agent_id: &str,
) -> Option<(StatusCode, ErrorResponse)> {
    let effective = agent.effective_admin_state();
    if effective.is_routable() {
        return None;
    }
    let reason_part = agent
        .admin_reason
        .as_deref()
        .map(|r| format!(": {r}"))
        .unwrap_or_default();
    Some((
        StatusCode::FORBIDDEN,
        ErrorResponse {
            error: format!(
                "agent {namespace}/{tenant}/{agent_id} is {}{reason_part}",
                effective.as_str(),
            ),
        },
    ))
}

/// Enforce the operator lifecycle on the caller's bound agent before a
/// task-driving A2A method (`message/send`, `tasks/cancel`): a Suspended
/// or Banned agent is rejected with 403, mirroring the bus `is_routable`
/// gate so the two protocols that share the agent identity model also
/// share its kill-switch.
///
/// The agent is resolved from the caller's grant binding for this
/// `(tenant, namespace)` scope. A caller bound to no agent (`Ok(None)`),
/// or bound to an id that was never registered, is unaffected — only a
/// registered, non-routable agent is rejected. Conflicting bindings are
/// an operator misconfiguration and are refused.
pub(crate) async fn enforce_agent_routable(
    state: &AppState,
    identity: &CallerIdentity,
    namespace: &str,
    tenant: &str,
) -> Result<(), (StatusCode, Json<ErrorResponse>)> {
    let agent_id = match identity.bus_agent_id_for_scope(tenant, namespace) {
        Ok(Some(id)) => id.to_string(),
        Ok(None) => return Ok(()),
        Err(e) => {
            return Err((
                StatusCode::FORBIDDEN,
                Json(ErrorResponse {
                    error: e.to_string(),
                }),
            ));
        }
    };
    let Some(agent) = load_caller_agent(state, namespace, tenant, &agent_id).await? else {
        return Ok(());
    };
    match agent_routability_rejection(&agent, namespace, tenant, &agent_id) {
        Some((status, body)) => Err((status, Json(body))),
        None => Ok(()),
    }
}

/// Load the caller's agent record from its bus-agent state key.
/// `Ok(None)` when the record does not exist (a binding to an
/// unregistered id has no lifecycle to enforce); `Err` only on a
/// store/decode failure.
async fn load_caller_agent(
    state: &AppState,
    namespace: &str,
    tenant: &str,
    agent_id: &str,
) -> Result<Option<Agent>, (StatusCode, Json<ErrorResponse>)> {
    let key = StateKey::new(
        namespace.to_string(),
        tenant.to_string(),
        KeyKind::BusAgent,
        agent_id.to_string(),
    );
    let gw = state.gateway.as_ref();
    match gw.state_store().get(&key).await {
        Ok(Some(raw)) => serde_json::from_str::<Agent>(&raw).map(Some).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: format!("corrupt agent record for {namespace}.{tenant}.{agent_id}: {e}"),
                }),
            )
        }),
        Ok(None) => Ok(None),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: e.to_string(),
            }),
        )),
    }
}

/// The `A2A-Version` response header, attached to every A2A response.
fn version_header() -> [(&'static str, &'static str); 1] {
    [(A2A_VERSION_HEADER, A2A_PROTOCOL_VERSION)]
}

// ---------------------------------------------------------------------
// JSON-RPC transport
// ---------------------------------------------------------------------

fn success_response(id: Value, result: Value) -> JsonRpcResponse {
    JsonRpcResponse {
        jsonrpc: "2.0",
        result: Some(result),
        error: None,
        id,
    }
}

fn error_response(id: Value, err: &A2aError) -> JsonRpcResponse {
    JsonRpcResponse {
        jsonrpc: "2.0",
        result: None,
        error: Some(err.to_jsonrpc()),
        id,
    }
}

/// Convert an internal Task into the schema-closed A2A 1.0 `ProtoJSON` view.
/// Acteon-only ownership, recovery and execution fields never cross the
/// protocol boundary.
pub(crate) fn project_v1_task(task: &Task) -> Result<Value, A2aError> {
    let mut value = to_value(task)?;
    let Some(object) = value.as_object_mut() else {
        return Err(A2aError::internal("internal error"));
    };
    for private in [
        "namespace",
        "tenant",
        "createdAt",
        "updatedAt",
        "lastProgressAt",
        "workingTtlMs",
        "pendingApprovalId",
        "chainId",
        "artifactStreams",
    ] {
        object.remove(private);
    }
    if let Some(status) = object.get_mut("status") {
        project_v1_status(status);
    }
    if let Some(history) = object.get_mut("history").and_then(Value::as_array_mut) {
        for message in history {
            project_v1_message(message);
        }
    }
    Ok(value)
}

fn project_v1_status(status: &mut Value) {
    let Some(object) = status.as_object_mut() else {
        return;
    };
    if let Some(state) = object.get_mut("state")
        && let Some(name) = state.as_str()
    {
        *state = Value::String(format!("TASK_STATE_{}", name.to_ascii_uppercase()));
    }
    if let Some(message) = object.get_mut("message") {
        project_v1_message(message);
    }
}

fn project_v1_message(message: &mut Value) {
    let Some(object) = message.as_object_mut() else {
        return;
    };
    if let Some(role) = object.get_mut("role")
        && let Some(name) = role.as_str()
    {
        *role = Value::String(format!("ROLE_{}", name.to_ascii_uppercase()));
    }
}
