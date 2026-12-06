//! Explicit individual-agent ingress; tenant-level A2A remains independent.
#![allow(clippy::wildcard_imports)]
use super::{
    AppState, a2a, a2a::A2A_PROTOCOL_VERSION, a2a_discovery, a2a_push, a2a_ssrf, dispatch,
    schemas::ErrorResponse,
};
use crate::execution_authority::{
    AgentServiceAuthorizationOpen, AgentServiceAuthorizationResolve, AgentServiceContinuation,
    AgentServiceInitialPushConfig, AgentServiceListPosition, AgentServiceListRequest,
    AgentServiceParent,
};
use crate::{
    auth::{
        identity::CallerIdentity, projection::AuthenticatedExecutionConfiguration, role::Permission,
    },
    execution_authority::{AgentServiceError, AgentServiceObservation, AgentServiceRequest},
};
use acteon_core::{
    ExecutionContextReference, PushAuthentication, StreamEvent, StreamEventType, Task, TaskMessage,
    TaskPushNotificationConfig, TaskState,
};
use acteon_executor::delegation::{
    PeerAuthorizationStatus, PeerCancelStatus, PeerContinuationStatus, PeerSendStatus,
};
use acteon_gateway::TaskScope;
use axum::{
    Extension, Json,
    extract::{Query, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures::stream::{self, Stream};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{convert::Infallible, sync::Arc, time::Duration};
use tokio::sync::broadcast;

use super::stream::ConnectionGuard;

const SOURCE_CONTEXT_HEADER: &str = "x-acteon-agent-source-context";
const EXECUTION_CONTEXT_HEADER: &str = "x-acteon-execution-context";

/// New service tasks use a fixed, operator-qualified runtime. Original context
/// injection for delegated host tools is a separate trusted-host operation.
#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentMessageSend {
    pub message: TaskMessage,
}

mod peer;
mod rpc;
mod rpc_push;
mod rpc_stream;
mod tasks;

pub use peer::*;
pub use rpc::rpc;
pub use tasks::*;

#[cfg(test)]
use peer::{PeerSubmissionAction, parse_peer_submission_action};
#[cfg(test)]
use rpc::{
    AgentRpcFailure, GovernedListTasksCursor, agent_rpc_error, agent_rpc_return_immediately,
    decode_agent_rpc_message, decode_governed_list_cursor, encode_governed_list_cursor,
    governed_rpc_requires_management, parse_agent_rpc, project_governed_v1_task,
    project_governed_v1_task_with_cancellation, validate_agent_rpc_tenant,
};
#[cfg(test)]
use tasks::parse_execution_context;

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AgentAuthorizationOpen {
    /// Opaque verifier-owned handle. Credentials must never be sent here.
    pub authorization_request_id: String,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AgentAuthorizationResolve {
    pub challenge_id: String,
}

fn parse_source_context(
    headers: &HeaderMap,
) -> Result<Option<acteon_core::ExecutionContextReference>, &'static str> {
    let Some(value) = headers.get(SOURCE_CONTEXT_HEADER) else {
        return Ok(None);
    };
    value
        .to_str()
        .ok()
        .filter(|v| v.len() <= 8192)
        .and_then(|v| URL_SAFE_NO_PAD.decode(v).ok())
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .map(Some)
        .ok_or("invalid_source_context")
}

fn service_error(cause: AgentServiceError) -> Response {
    let (status, code) = match cause {
        AgentServiceError::Invalid => (StatusCode::BAD_REQUEST, "invalid_agent_service_request"),
        AgentServiceError::Forbidden => (StatusCode::FORBIDDEN, "agent_service_authority_required"),
        AgentServiceError::NotFound => (StatusCode::NOT_FOUND, "service_task_unavailable"),
        AgentServiceError::Conflict => (StatusCode::CONFLICT, "agent_service_conflict"),
        AgentServiceError::Limits => (
            StatusCode::TOO_MANY_REQUESTS,
            "agent_service_limits_exhausted",
        ),
        AgentServiceError::Unavailable => (
            StatusCode::SERVICE_UNAVAILABLE,
            "agent_services_unavailable",
        ),
    };
    error(status, code)
}

fn peer_error(cause: crate::execution_authority::AgentPeerTransportError) -> Response {
    use crate::execution_authority::AgentPeerTransportError;
    let (status, code) = match cause {
        AgentPeerTransportError::Invalid => (StatusCode::BAD_REQUEST, "invalid_agent_peer_request"),
        AgentPeerTransportError::Forbidden => {
            (StatusCode::FORBIDDEN, "agent_peer_authority_required")
        }
        AgentPeerTransportError::NotFound => {
            (StatusCode::NOT_FOUND, "agent_peer_source_unavailable")
        }
        AgentPeerTransportError::Conflict => {
            (StatusCode::CONFLICT, "agent_peer_submission_conflict")
        }
        AgentPeerTransportError::Unavailable => {
            (StatusCode::SERVICE_UNAVAILABLE, "agent_peer_unavailable")
        }
    };
    error(status, code)
}

fn error(status: StatusCode, code: &str) -> Response {
    (
        status,
        [
            ("a2a-version", A2A_PROTOCOL_VERSION),
            ("cache-control", "no-store"),
        ],
        Json(ErrorResponse { error: code.into() }),
    )
        .into_response()
}

#[cfg(test)]
mod rpc_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn official_message_role_is_normalized_without_accepting_missing_content() {
        let message = decode_agent_rpc_message(&json!({
            "message": {
                "role": "ROLE_USER",
                "messageId": "m-1",
                "parts": [{"kind":"text", "text":"inspect"}]
            }
        }))
        .unwrap();
        assert_eq!(message.role, acteon_core::TaskRole::User);
        assert!(decode_agent_rpc_message(&json!({})).is_err());
    }

    #[test]
    fn governed_rpc_marks_inline_push_as_management_and_preserves_send_options() {
        let params = json!({
            "configuration": {
                "returnImmediately": true,
                "taskPushNotificationConfig": {"url":"https://example.test/push"}
            }
        });
        assert!(agent_rpc_return_immediately(&params).unwrap());
        assert!(governed_rpc_requires_management("SendMessage", &params));
    }

    #[test]
    fn governed_rpc_binds_tenant_to_the_selected_interface() {
        let failure = validate_agent_rpc_tenant(&json!({"tenant":"other"}), "acme").unwrap_err();
        assert_eq!(failure.code, -32602);
        validate_agent_rpc_tenant(&json!({"tenant":"acme"}), "acme").unwrap();
    }

    #[test]
    fn governed_projection_removes_private_runtime_binding_metadata() {
        let mut task = Task::new("11111111-1111-4111-8111-111111111111", "prod", "acme");
        task.metadata.insert(
            acteon_gateway::agent_runtime::GOVERNED_TASK_METADATA_KEY.into(),
            json!({"execution_id":"private", "binding_digest":"private"}),
        );
        task.metadata.insert("public-label".into(), json!("kept"));
        let projected = project_governed_v1_task(&task).unwrap();
        assert!(
            projected
                .pointer("/metadata/acteon_governed_execution")
                .is_none()
        );
        assert_eq!(
            projected.pointer("/metadata/public-label"),
            Some(&json!("kept"))
        );
        assert!(projected.get("namespace").is_none());
    }

    #[test]
    fn exact_agent_rpc_accepts_one_request_and_rejects_batches() {
        let parsed = parse_agent_rpc(
            r#"{"jsonrpc":"2.0","method":"GetTask","params":{"id":"task"},"id":7}"#,
        )
        .unwrap();
        assert_eq!(parsed.method, "GetTask");
        assert_eq!(parsed.id, json!(7));
        assert!(parse_agent_rpc("[]").is_err());
    }

    #[test]
    fn governed_rpc_uses_canonical_typed_capability_errors() {
        let response = agent_rpc_error(
            json!(3),
            AgentRpcFailure::extended_card_not_configured("missing"),
        );
        let encoded = serde_json::to_value(response).unwrap();
        assert_eq!(encoded["error"]["code"], -32007);
        assert_eq!(
            encoded.pointer("/error/data/0/reason"),
            Some(&json!("EXTENDED_AGENT_CARD_NOT_CONFIGURED"))
        );
    }

    #[test]
    fn governed_list_cursor_is_schema_closed_and_filter_bound() {
        let cursor = GovernedListTasksCursor {
            schema: 1,
            updated_at: "2026-10-10T12:00:00Z".parse().unwrap(),
            task_id: "11111111-1111-4111-8111-111111111111".into(),
            visibility_binding: "a".repeat(64),
            page_size: 25,
            context_id: Some("incident-42".into()),
            status: Some("TASK_STATE_WORKING".into()),
            history_length: Some(2),
            status_timestamp_after: Some("2026-10-10T11:00:00Z".parse().unwrap()),
            include_artifacts: true,
        };
        let encoded = encode_governed_list_cursor(&cursor).unwrap();
        assert_eq!(decode_governed_list_cursor(&encoded).unwrap(), cursor);
        assert!(decode_governed_list_cursor("not-base64!").is_err());

        let invalid = URL_SAFE_NO_PAD.encode(
            serde_json::to_vec(&json!({
                "schema":2,
                "updatedAt":"2026-10-10T12:00:00Z",
                "taskId":"11111111-1111-4111-8111-111111111111",
                "visibilityBinding":"binding",
                "pageSize":25,
                "contextId":null,"status":null,"historyLength":null,
                "statusTimestampAfter":null,"includeArtifacts":false
            }))
            .unwrap(),
        );
        assert!(decode_governed_list_cursor(&invalid).is_err());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn execution_context_header_is_single_bounded_and_typed() {
        let context = serde_json::json!({
            "context_id":"11111111-1111-4111-8111-111111111111",
            "execution_id":"22222222-2222-4222-8222-222222222222",
            "namespace":"prod", "tenant":"acme",
            "principal":{"id":"caller-agent","kind":"agent"},
            "request_digest":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        });
        let encoded = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&context).unwrap());
        let mut headers = HeaderMap::new();
        headers.insert(EXECUTION_CONTEXT_HEADER, encoded.parse().unwrap());
        assert!(parse_execution_context(&headers).unwrap().is_some());
        headers.append(EXECUTION_CONTEXT_HEADER, encoded.parse().unwrap());
        assert_eq!(
            parse_execution_context(&headers),
            Err("invalid_execution_context")
        );
        let mut malformed = HeaderMap::new();
        malformed.insert(EXECUTION_CONTEXT_HEADER, "bm90LWpzb24".parse().unwrap());
        assert_eq!(
            parse_execution_context(&malformed),
            Err("invalid_execution_context")
        );

        let mut context_only = HeaderMap::new();
        context_only.insert(EXECUTION_CONTEXT_HEADER, encoded.parse().unwrap());
        assert!(matches!(
            parse_parent(&context_only),
            Err("invalid_execution_permits")
        ));
        let mut permits_only = HeaderMap::new();
        permits_only.insert("x-acteon-execution-permits", "[]".parse().unwrap());
        assert!(matches!(
            parse_parent(&permits_only),
            Err("execution_context_required")
        ));
        let mut paired = HeaderMap::new();
        paired.insert(EXECUTION_CONTEXT_HEADER, encoded.parse().unwrap());
        paired.insert(
            "x-acteon-execution-permits",
            "[{\"id\":\"p\",\"accepted_revision\":1}]".parse().unwrap(),
        );
        assert!(matches!(parse_parent(&paired), Ok(Some(_))));
    }

    #[test]
    fn peer_submission_actions_require_a_uuid_and_known_suffix() {
        let id = "11111111-1111-4111-8111-111111111111";
        assert_eq!(
            parse_peer_submission_action(&format!("{id}:refresh")),
            Some((
                uuid::Uuid::parse_str(id).unwrap(),
                PeerSubmissionAction::Refresh
            ))
        );
        assert_eq!(
            parse_peer_submission_action(&format!("{id}:cancel")),
            Some((
                uuid::Uuid::parse_str(id).unwrap(),
                PeerSubmissionAction::Cancel
            ))
        );
        assert_eq!(parse_peer_submission_action(id), None);
        assert_eq!(parse_peer_submission_action(&format!("{id}:unknown")), None);
        assert_eq!(parse_peer_submission_action("not-a-uuid:refresh"), None);
    }

    #[test]
    fn cancellation_projection_distinguishes_request_from_confirmed_finality() {
        let mut task = Task::new("job-1", "prod", "acme");
        let pending = project_governed_v1_task_with_cancellation(
            &task,
            true,
            false,
            Some(&acteon_executor::governed::abort::ProviderAbortStatus::RestrictedOnly),
        )
        .unwrap();
        assert_eq!(pending["status"]["state"], "TASK_STATE_SUBMITTED");
        assert_eq!(
            pending["metadata"]["acteonCancellation"],
            serde_json::json!({
                "state":"requested", "futureStartsBlocked":true,
                "providerAbort":{"state":"restricted_only"}
            })
        );

        task.transition_to(TaskState::Canceled, None).unwrap();
        let confirmed =
            project_governed_v1_task_with_cancellation(&task, true, true, None).unwrap();
        assert_eq!(confirmed["status"]["state"], "TASK_STATE_CANCELED");
        assert_eq!(
            confirmed["metadata"]["acteonCancellation"]["state"],
            "confirmed"
        );
        let error = agent_rpc_error(Value::Null, AgentRpcFailure::task_not_cancelable("job-1"));
        assert_eq!(
            error.error.unwrap().data.unwrap()[0]["reason"],
            "TASK_NOT_CANCELABLE"
        );
    }
}
