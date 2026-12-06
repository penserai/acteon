//! Phase 1 bus API: topics CRUD + publish + subscribe.
//!
//! All endpoints return `503 Service Unavailable` when the server was
//! compiled without the `bus` feature or when `[bus].enabled = false`
//! in the TOML config. On the feature-enabled path they interact with
//! an `acteon_bus::SharedBackend` held in [`super::AppState`]. The
//! reference is a plain code span rather than a rustdoc link because
//! `acteon_bus` is only in scope when built with `--features bus`, and
//! CI's `cargo doc` runs with default features.
//
// The handlers all use `Result<_, axum::response::Response>` for early-
// return error paths so each error path can shape its own status +
// body without a custom error enum and `IntoResponse` impl. The Err
// variant is large because `Response` carries a body buffer, but it's
// constructed only on errors and consumed immediately, so the size is
// not a real cost — silence the lint module-wide.
#![allow(clippy::result_large_err, clippy::wildcard_imports)]

use crate::auth::context::{ScopedJson, ScopedQuery};
use std::collections::{BTreeMap, HashMap};

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

#[cfg(feature = "bus")]
use axum::response::sse::{Event, KeepAlive, Sse};
#[cfg(feature = "bus")]
use futures::StreamExt;
#[cfg(feature = "bus")]
use futures::stream::Stream;
#[cfg(feature = "bus")]
use std::convert::Infallible;
#[cfg(feature = "bus")]
use std::time::Duration;

use super::AppState;
#[cfg(feature = "bus")]
use super::registry_guard;
use super::schemas::ErrorResponse;

#[cfg(feature = "bus")]
use crate::auth::identity::CallerIdentity;
#[cfg(feature = "bus")]
use crate::auth::role::Permission;
#[cfg(feature = "bus")]
use acteon_core::Topic;
#[cfg(feature = "bus")]
use acteon_state::{KeyKind, StateKey};

mod agents;
mod approvals;
mod conversations;
mod schemas;
mod streams;
mod subscriptions;
mod tools;
mod topics;

pub use agents::*;
pub use approvals::*;
pub use conversations::*;
pub use schemas::*;
pub use streams::*;
pub use subscriptions::*;
pub use tools::*;
pub use topics::*;

#[cfg(all(test, feature = "bus"))]
use agents::agent_to_response;
#[cfg(feature = "bus")]
use approvals::park_tool_call_for_approval;
#[cfg(feature = "bus")]
use conversations::load_conversation;
#[cfg(feature = "bus")]
use schemas::{
    delivery_validation_response, ensure_schema_in_validator, validate_payload_against_topic_schema,
};
#[cfg(feature = "bus")]
pub(super) use subscriptions::load_subscription;

/// Authorization helper shared by the bus handlers.
///
/// Every bus endpoint that touches a specific `(namespace, tenant)` —
/// create/delete/publish/subscribe — flows through this. It checks the
/// caller has the base permission for the action class (dispatch-style
/// for producers, stream-subscribe for consumers) and that their grant
/// covers the tenant + namespace of the target topic, treating
/// `provider=bus` and `action_type=publish|subscribe|manage` as the
/// fourth/fifth dimensions of the grant match so operators can lock
/// down bus access independently from regular action dispatch.
#[cfg(feature = "bus")]
#[allow(clippy::result_large_err)]
// The `Err` variant is an `axum::response::Response` (the rejection
// we want the handler to return verbatim). Boxing it would force
// an extra alloc in the hot happy-path; the Result is only ever
// constructed in these handlers and never stored, so the large-err
// lint isn't a concern here.
pub(super) fn authorize_bus_op(
    identity: &CallerIdentity,
    tenant: &str,
    namespace: &str,
    action: BusOp,
) -> Result<(), axum::response::Response> {
    let (permission, action_verb) = match action {
        BusOp::StageControl => (Permission::OperationsManage, "stage_control"),
        BusOp::StageReplay => (Permission::OperationsManage, "stage_replay"),
        BusOp::StageRead => (Permission::AuditRead, "stage_read"),
        BusOp::StageManage => (Permission::OperationsManage, "stage_manage"),
        BusOp::Manage => (Permission::OperationsManage, "manage"),
        BusOp::Publish => (Permission::Dispatch, "publish"),
        BusOp::Subscribe => (Permission::StreamSubscribe, "subscribe"),
        BusOp::ManageSchema => (Permission::OperationsManage, "schema"),
        BusOp::SchemaRead => (Permission::Dispatch, "schema"),
        BusOp::ManageAgent => (Permission::OperationsManage, "agent"),
        BusOp::AgentAccess | BusOp::AgentRead => (Permission::Dispatch, "agent"),
        BusOp::ManageConversation => (Permission::OperationsManage, "conversation"),
        BusOp::ConversationAccess | BusOp::ConversationRead => {
            (Permission::Dispatch, "conversation")
        }
    };
    if !identity.role.has_permission(permission) {
        return Err((
            StatusCode::FORBIDDEN,
            Json(ErrorResponse {
                error: format!("insufficient role for bus.{action_verb}: requires {permission:?}"),
            }),
        )
            .into_response());
    }
    if !identity.is_authorized(tenant, namespace, "bus", action_verb) {
        return Err((
            StatusCode::FORBIDDEN,
            Json(ErrorResponse {
                error: format!(
                    "forbidden: no grant covers tenant={tenant}, namespace={namespace}, provider=bus, action={action_verb}"
                ),
            }),
        )
            .into_response());
    }
    Ok(())
}

#[cfg(feature = "bus")]
#[derive(Clone, Copy)]
pub(super) enum BusOp {
    StageReplay,
    StageControl,
    StageRead,
    StageManage,
    /// Topic CRUD (create / delete).
    Manage,
    /// Produce to a topic.
    Publish,
    /// Subscribe (SSE) to a topic.
    Subscribe,
    /// Schema CRUD + topic-binding CRUD (Phase 3).
    ManageSchema,
    /// Schema observation keeps the existing dispatch-role ceiling.
    SchemaRead,
    /// Agent registry mutations. Heartbeat and send use `AgentAccess`;
    /// sending additionally requires Publish on the underlying inbox.
    ManageAgent,
    /// Runtime agent access without registry-management authority.
    AgentAccess,
    /// Read registered agent metadata.
    AgentRead,
    /// Conversation administration and approval decisions. Runtime messages
    /// use `ConversationAccess` plus Publish; observation uses `ConversationRead`.
    ManageConversation,
    /// Append runtime messages without conversation-administration authority.
    ConversationAccess,
    /// Observe conversation metadata and history.
    ConversationRead,
}

/// Parse a `namespace.tenant.name` Kafka topic string.
///
/// Returns the `(namespace, tenant)` pair used for tenant scoping plus
/// the leaf name so callers can log a consistent identifier.
#[cfg(feature = "bus")]
fn parse_kafka_name(topic: &str) -> Result<(&str, &str, &str), String> {
    let parts: Vec<&str> = topic.splitn(3, '.').collect();
    if parts.len() != 3 || parts.iter().any(|p| p.is_empty()) {
        return Err(format!(
            "invalid topic '{topic}' (expected namespace.tenant.name)"
        ));
    }
    Ok((parts[0], parts[1], parts[2]))
}

/// Caps on user-supplied headers across every publish-style handler.
/// Sized to fit comfortably within typical Kafka `message.max.bytes`
/// budgets while leaving room for the payload, so a misbehaving
/// caller can't blow up the producer's memory or wedge the broker
/// connection with oversized records.
#[cfg(feature = "bus")]
const MAX_USER_HEADER_COUNT: usize = 20;
#[cfg(feature = "bus")]
const MAX_USER_HEADER_KEY_BYTES: usize = 256;
#[cfg(feature = "bus")]
const MAX_USER_HEADER_VALUE_BYTES: usize = 4096;

/// How often the busy scan loops in `lookup_tool_result` and
/// `replay_conversation_messages` yield back to the tokio executor
/// while skipping non-matching records. `stream.next()` may return
/// `Poll::Ready` repeatedly when the consumer has buffered data, so
/// without an explicit yield a long lookup on a busy topic could
/// monopolize a single-threaded executor and starve other tasks.
#[cfg(feature = "bus")]
const SCAN_YIELD_EVERY: u32 = 256;

/// Adapt the domain-owned bounded CAS operation to HTTP responses.
#[cfg(feature = "bus")]
#[allow(clippy::result_large_err)]
async fn cas_update<T, F>(
    state: &AppState,
    key: &StateKey,
    missing_msg: &str,
    mutate: F,
) -> Result<T, axum::response::Response>
where
    T: serde::Serialize + serde::de::DeserializeOwned,
    F: FnMut(&mut T) -> Result<(), axum::response::Response>,
{
    let store: std::sync::Arc<dyn acteon_state::StateStore> = {
        let gw = state.gateway.as_ref();
        gw.state_store().clone()
    };
    crate::bus_operations::agent_conversation::cas_update(store.as_ref(), key, mutate)
        .await
        .map_err(|error| match error {
            crate::bus_operations::agent_conversation::CasUpdateError::Missing => (
                StatusCode::NOT_FOUND,
                Json(ErrorResponse {
                    error: missing_msg.to_string(),
                }),
            )
                .into_response(),
            crate::bus_operations::agent_conversation::CasUpdateError::Rejected(response) => {
                response
            }
            crate::bus_operations::agent_conversation::CasUpdateError::Contention => (
                StatusCode::CONFLICT,
                Json(ErrorResponse {
                    error: format!("state at {} is changing too fast; retry", key.canonical()),
                }),
            )
                .into_response(),
            crate::bus_operations::agent_conversation::CasUpdateError::State(error) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: error.to_string(),
                }),
            )
                .into_response(),
            crate::bus_operations::agent_conversation::CasUpdateError::Decode(error) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: format!("corrupt state record at {}: {error}", key.canonical()),
                }),
            )
                .into_response(),
        })
}

/// Caps on operator-supplied `labels` maps across all create/update
/// DTOs. Labels are persisted in the state store and replayed via
/// `list_*` handlers — without bounds, a single registration could
/// bloat the row and OOM the gateway during a list scan.
#[cfg(feature = "bus")]
const MAX_LABELS_COUNT: usize = 32;
#[cfg(feature = "bus")]
const MAX_LABEL_KEY_BYTES: usize = 256;
#[cfg(feature = "bus")]
const MAX_LABEL_VALUE_BYTES: usize = 4096;

/// Validate a caller-supplied labels map. Same rationale as
/// [`validate_user_headers`] but applied to the persisted-state path
/// rather than the publish path.
#[cfg(feature = "bus")]
fn validate_user_labels(
    labels: &std::collections::HashMap<String, String>,
) -> Result<(), axum::response::Response> {
    if labels.len() > MAX_LABELS_COUNT {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                error: format!(
                    "too many labels: {}; max is {MAX_LABELS_COUNT}",
                    labels.len()
                ),
            }),
        )
            .into_response());
    }
    for (k, v) in labels {
        if k.len() > MAX_LABEL_KEY_BYTES {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse {
                    error: format!(
                        "label key length {} exceeds {MAX_LABEL_KEY_BYTES} bytes",
                        k.len()
                    ),
                }),
            )
                .into_response());
        }
        if v.len() > MAX_LABEL_VALUE_BYTES {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse {
                    error: format!(
                        "label '{k}' value length {} exceeds {MAX_LABEL_VALUE_BYTES} bytes",
                        v.len()
                    ),
                }),
            )
                .into_response());
        }
    }
    Ok(())
}

/// Encode a per-partition offset map as an opaque resume token.
/// URL-safe base64 of a JSON object so clients can pass it back
/// through query strings without manual escaping. Cheap to decode and
/// debug-readable when base64-decoded.
#[cfg(feature = "bus")]
fn encode_replay_cursor(offsets: &std::collections::BTreeMap<i32, i64>) -> String {
    use base64::Engine;
    // Render as `{"P": O, "P": O}`; serde_json keeps key order via
    // the BTreeMap, so the cursor is stable for a given offset map.
    let json = serde_json::to_string(offsets).unwrap_or_else(|_| "{}".to_string());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json.as_bytes())
}

/// Hard cap on a decoded replay cursor's length, in bytes. A cursor
/// is a JSON object of `{partition: offset}` — at JSON cost of ~20
/// bytes per entry, 8 KB comfortably fits ~400 partitions, well past
/// any realistic Kafka topic. Capping here keeps a malicious client
/// from forcing the server to allocate megabytes for `serde_json` to
/// chew through before any business logic runs.
#[cfg(feature = "bus")]
const MAX_REPLAY_CURSOR_BYTES: usize = 8 * 1024;

/// Decode a cursor produced by [`encode_replay_cursor`]. Tolerates a
/// missing or malformed token with a structured error so the handler
/// can surface a 400. Caps the decoded payload at
/// [`MAX_REPLAY_CURSOR_BYTES`] *before* the JSON parse so a hostile
/// client can't trigger a CPU/memory denial-of-service by sending a megabyte of
/// nested JSON in the query string.
#[cfg(feature = "bus")]
fn decode_replay_cursor(s: &str) -> Result<std::collections::BTreeMap<i32, i64>, String> {
    use base64::Engine;
    // Reject the encoded form first to skip the base64 work entirely
    // when the input is already too big. Base64 expands ~33%, so
    // anything past `MAX * 4 / 3 + a few` bytes can't possibly decode
    // to ≤ MAX bytes.
    if s.len() > MAX_REPLAY_CURSOR_BYTES * 4 / 3 + 4 {
        return Err(format!(
            "cursor too large: {} encoded bytes (max ~{} encoded)",
            s.len(),
            MAX_REPLAY_CURSOR_BYTES * 4 / 3
        ));
    }
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(s.as_bytes())
        .map_err(|e| format!("base64: {e}"))?;
    if raw.len() > MAX_REPLAY_CURSOR_BYTES {
        return Err(format!(
            "cursor too large: {} decoded bytes (max {MAX_REPLAY_CURSOR_BYTES})",
            raw.len()
        ));
    }
    let json = std::str::from_utf8(&raw).map_err(|e| format!("utf8: {e}"))?;
    serde_json::from_str::<std::collections::BTreeMap<i32, i64>>(json)
        .map_err(|e| format!("json: {e}"))
}

/// Validate a caller-supplied header map. Rejects anything that looks
/// like an attempt to oversize the publish path. The reserved
/// `acteon.*` prefix is checked separately by each handler so the
/// error message can describe which path the prefix conflict came
/// from.
#[cfg(feature = "bus")]
#[allow(clippy::result_large_err)]
fn validate_user_headers(
    headers: &std::collections::BTreeMap<String, String>,
) -> Result<(), axum::response::Response> {
    if headers.len() > MAX_USER_HEADER_COUNT {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                error: format!(
                    "too many headers: {}; max is {MAX_USER_HEADER_COUNT}",
                    headers.len()
                ),
            }),
        )
            .into_response());
    }
    for (k, v) in headers {
        if k.len() > MAX_USER_HEADER_KEY_BYTES {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse {
                    error: format!(
                        "header key length {} exceeds {MAX_USER_HEADER_KEY_BYTES} bytes",
                        k.len()
                    ),
                }),
            )
                .into_response());
        }
        if v.len() > MAX_USER_HEADER_VALUE_BYTES {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse {
                    error: format!(
                        "header '{k}' value length {} exceeds {MAX_USER_HEADER_VALUE_BYTES} bytes",
                        v.len()
                    ),
                }),
            )
                .into_response());
        }
    }
    Ok(())
}

#[cfg(feature = "bus")]
const BUS_SCAN_DEADLINE: std::time::Duration = std::time::Duration::from_secs(2);

#[cfg(feature = "bus")]
async fn bus_bounded_page(
    store: &dyn acteon_state::StateStore,
    namespace: Option<&str>,
    tenant: Option<&str>,
    kind: KeyKind,
    prefix: Option<&str>,
    after: Option<&str>,
    limit: usize,
) -> Result<acteon_state::BoundedStateScanPage, acteon_state::StateError> {
    let bounded_limit = limit.clamp(1, 100);
    match (namespace, tenant) {
        (Some(ns), Some(t)) => tokio::time::timeout(
            BUS_SCAN_DEADLINE,
            store.scan_keys_page_bounded(ns, t, kind, prefix, after, bounded_limit),
        )
        .await
        .map_err(|_| acteon_state::StateError::Timeout(BUS_SCAN_DEADLINE))?,
        _ => tokio::time::timeout(
            BUS_SCAN_DEADLINE,
            store.scan_keys_by_kind_page_bounded(kind, after, bounded_limit),
        )
        .await
        .map_err(|_| acteon_state::StateError::Timeout(BUS_SCAN_DEADLINE))?,
    }
}

#[cfg(feature = "bus")]
async fn bus_bounded_collect_scoped(
    store: &dyn acteon_state::StateStore,
    namespace: &str,
    tenant: &str,
    kind: KeyKind,
    prefix: Option<&str>,
    max_pages: usize,
) -> Result<Vec<(String, String)>, acteon_state::StateError> {
    let mut rows = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..max_pages {
        let page = tokio::time::timeout(
            BUS_SCAN_DEADLINE,
            store.scan_keys_page_bounded(
                namespace,
                tenant,
                kind.clone(),
                prefix,
                cursor.as_deref(),
                100,
            ),
        )
        .await
        .map_err(|_| acteon_state::StateError::Timeout(BUS_SCAN_DEADLINE))??;
        rows.extend(page.entries);
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => return Ok(rows),
        }
    }
    Err(acteon_state::StateError::Backend(
        "bounded discovery budget exceeded".into(),
    ))
}

fn service_unavailable(msg: &str) -> axum::response::Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(ErrorResponse {
            error: msg.to_string(),
        }),
    )
        .into_response()
}

/// Enforce read-side participant ACL. The write-side handlers
/// (`append_conversation_message`, `post_tool_call`,
/// `post_tool_result`) already gate on the envelope's `sender`; the
/// Resolve the bus agent identity bound to the caller for the
/// conversation's `(namespace, tenant)` scope, then enforce the
/// conversation's participant ACL against it.
///
/// **Phase 10 (Item 2)**: this replaces the V1 `as_agent` query
/// parameter — the agent identity is now drawn from the
/// authenticated grant, not from a caller-supplied URL parameter.
/// A caller that wants to read a private conversation must hold
/// an API key whose grant for the conversation's scope binds an
/// `agent_id` that's on the participant list.
///
/// Contract:
/// - Empty participants list → ACL is open. The resolver still
///   returns the bound `agent_id` (or `None` if no grant binds),
///   so the caller's read-side code can stamp audit headers
///   accurately.
/// - Non-empty list → the grant-bound `agent_id` must be on the
///   list. Otherwise 403.
/// - Grant ambiguity (multiple matching grants bind to different
///   `agent_id` values) → 500. Operator misconfig; we refuse to
///   guess.
#[cfg(feature = "bus")]
fn enforce_conversation_read_acl(
    identity: &CallerIdentity,
    conv: &acteon_core::Conversation,
) -> Result<Option<String>, axum::response::Response> {
    let resolved = match identity.bus_agent_id_for_scope(&conv.tenant, &conv.namespace) {
        Ok(v) => v.map(str::to_string),
        Err(e) => {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: format!("operator misconfiguration: {e}"),
                }),
            )
                .into_response());
        }
    };
    if conv.participants.is_empty() {
        return Ok(resolved);
    }
    match &resolved {
        Some(a) if conv.participants.iter().any(|p| p == a) => Ok(resolved),
        Some(a) => Err((
            StatusCode::FORBIDDEN,
            Json(ErrorResponse {
                error: format!(
                    "grant-bound agent '{a}' is not a participant of conversation {}; cannot read",
                    conv.conversation_id
                ),
            }),
        )
            .into_response()),
        None => Err((
            StatusCode::FORBIDDEN,
            Json(ErrorResponse {
                error: format!(
                    "conversation {} has a participant ACL but the caller's grant for {}.{} binds no agent_id; mint an API key whose grant carries an agent_id on the participant list",
                    conv.conversation_id, conv.namespace, conv.tenant
                ),
            }),
        )
            .into_response()),
    }
}

/// **Phase 10 (Item 2)**: resolve the agent identity to stamp on a
/// bus envelope being posted.
///
/// Returns:
/// - `Ok(Some(id))` — the caller's grant binds this id for the
///   target scope. Use it as the envelope's `sender`.
/// - `Ok(None)` — caller is authorized for the scope but no grant
///   binds an `agent_id`. Open conversations accept this; private
///   conversations reject below in the participant-ACL check on
///   the write handlers.
/// - `Err(Response)` — operator misconfig (conflicting grants).
#[cfg(feature = "bus")]
#[allow(clippy::result_large_err)]
fn resolve_bus_sender(
    identity: &CallerIdentity,
    namespace: &str,
    tenant: &str,
) -> Result<Option<String>, axum::response::Response> {
    match identity.bus_agent_id_for_scope(tenant, namespace) {
        Ok(v) => Ok(v.map(str::to_string)),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: format!("operator misconfiguration: {e}"),
            }),
        )
            .into_response()),
    }
}

/// **Phase 10 (Item 2)**: enforce that a caller-supplied envelope
/// `sender` field matches the grant-derived agent identity.
///
/// Three valid configurations:
/// 1. Caller's grant binds an `agent_id`, envelope's `sender` is
///    `None`: stamp the grant's id and continue.
/// 2. Caller's grant binds an `agent_id`, envelope's `sender` is
///    set: must match the grant's id, otherwise 403.
/// 3. Caller's grant binds no `agent_id`, envelope's `sender` is
///    `None`: leave it `None` (works for open conversations; the
///    participant-ACL check below catches private ones).
///
/// Caller-supplied `sender` *without* a grant binding is rejected
/// — that was the V1 hole this phase closes.
#[cfg(feature = "bus")]
#[allow(clippy::result_large_err)]
fn override_envelope_sender(
    identity: &CallerIdentity,
    namespace: &str,
    tenant: &str,
    envelope_sender: &mut Option<String>,
) -> Result<(), axum::response::Response> {
    let bound = resolve_bus_sender(identity, namespace, tenant)?;
    match (&bound, envelope_sender.as_deref()) {
        (Some(id), None) => {
            *envelope_sender = Some(id.clone());
            Ok(())
        }
        (Some(id), Some(claimed)) if claimed == id => Ok(()),
        (Some(id), Some(claimed)) => Err((
            StatusCode::FORBIDDEN,
            Json(ErrorResponse {
                error: format!(
                    "envelope sender '{claimed}' does not match grant-bound agent '{id}' for {namespace}.{tenant}",
                ),
            }),
        )
            .into_response()),
        (None, None) => Ok(()),
        (None, Some(claimed)) => Err((
            StatusCode::FORBIDDEN,
            Json(ErrorResponse {
                error: format!(
                    "envelope sender '{claimed}' was claimed but the caller's grant for {namespace}.{tenant} binds no agent_id; sender claims are no longer accepted as operator-asserted",
                ),
            }),
        )
            .into_response()),
    }
}

#[cfg(all(test, feature = "bus"))]
mod tests {
    //! Unit tests for the admin-state response shape + filter
    //! semantics. The end-to-end `set_agent_admin_state` flow is
    //! exercised by the integration test in `crates/server/tests/`;
    //! these tests pin the wire surface (the field names + the
    //! effective-state semantics) so a future change can't silently
    //! degrade them.
    use super::*;
    use acteon_core::{Agent, AgentAdminState};
    use chrono::{Duration, Utc};

    #[test]
    fn response_carries_admin_state_active_for_fresh_agent() {
        let a = Agent::new("p", "ns", "demo");
        let r = agent_to_response(&a);
        assert_eq!(r.admin_state, "active");
        assert!(r.admin_reason.is_none());
        assert!(r.admin_set_by.is_none());
        assert!(r.admin_set_at.is_none());
        assert!(r.admin_expires_at.is_none());
    }

    #[test]
    fn response_carries_banned_with_reason() {
        let mut a = Agent::new("p", "ns", "demo");
        a.apply_admin_state(
            AgentAdminState::Banned,
            Some("repeated abuse".into()),
            Some("op@acme.io".into()),
            None,
        );
        let r = agent_to_response(&a);
        assert_eq!(r.admin_state, "banned");
        assert_eq!(r.admin_reason.as_deref(), Some("repeated abuse"));
        // The operator's identity IS exposed on the admin response —
        // operators reading the dashboard want to know who acted.
        // It's only the `send` 403 that omits it.
        assert_eq!(r.admin_set_by.as_deref(), Some("op@acme.io"));
        assert!(r.admin_set_at.is_some());
    }

    #[test]
    fn response_reports_effective_state_after_suspend_expires() {
        let mut a = Agent::new("p", "ns", "demo");
        let past = Utc::now() - Duration::hours(1);
        a.apply_admin_state(AgentAdminState::Suspended, None, None, Some(past));
        let r = agent_to_response(&a);
        // Stored state is Suspended; effective state past the expiry
        // is Active — the response must show the effective state so
        // the dashboard doesn't mislead the operator.
        assert_eq!(r.admin_state, "active");
    }

    #[test]
    fn list_params_admin_state_field_round_trips() {
        // The serde derive on `ListAgentsParams` is what backs the
        // `?admin_state=banned` query parameter — pin the field name
        // explicitly so a future rename doesn't silently change the
        // wire contract.
        let q: ListAgentsParams =
            serde_json::from_value(serde_json::json!({"admin_state": "banned"})).unwrap();
        assert_eq!(q.admin_state.as_deref(), Some("banned"));
    }

    #[test]
    fn set_admin_state_request_deserializes_snake_case_enum() {
        // The body parses the enum via serde — the snake_case
        // representation must agree with the `as_str()` token the
        // filter uses, otherwise the operator dashboard would issue
        // a `banned` body and the agent would show as `Banned` in
        // the listing but fail to filter on `?admin_state=banned`.
        let req: SetAgentAdminStateRequest = serde_json::from_value(serde_json::json!({
            "admin_state": "banned",
            "reason": "exfiltration"
        }))
        .unwrap();
        assert!(matches!(req.admin_state, AgentAdminState::Banned));
        assert_eq!(req.reason.as_deref(), Some("exfiltration"));
    }
}

crate::auth::context::scoped_body!(
    CreateConversationRequest,
    CreateSchemaRequest,
    CreateSubscriptionRequest,
    CreateTopicRequest,
    PublishRequest,
    RegisterAgentRequest
);
