//! Authenticated individual-agent services. Receipts are host-owned provenance;
//! never derive their source context from model messages or task metadata.
#![allow(clippy::wildcard_imports)]

mod peer;
mod rpc;
mod tasks;

#[cfg(test)]
mod tests;

use crate::{ActeonClient, Error, PermitReference, a2a::A2A_PROTOCOL_VERSION};
use acteon_core::{ExecutionContextReference, Task, TaskMessage, TaskState};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures::{Stream, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    pin::Pin,
    task::{Context, Poll},
};

pub const AGENT_SOURCE_CONTEXT_HEADER: &str = "x-acteon-agent-source-context";
pub const AGENT_EXECUTION_CONTEXT_HEADER: &str = "x-acteon-execution-context";
const EXECUTION_PERMITS_HEADER: &str = "x-acteon-execution-permits";

/// Existing verified authority carried into a delegated peer invocation.
/// The server revalidates the opaque reference, caller credential and permits.
pub struct AgentServiceParent<'a> {
    pub execution_context: &'a ExecutionContextReference,
    pub permits: &'a [PermitReference],
}

/// Persist this receipt in host state. Acceptance is not proof of execution.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentServiceReceipt {
    pub task: Task,
    namespace: String,
    tenant: String,
    agent: String,
    task_id: String,
    source_context: String,
}

/// Filters for the official exact-agent `ListTasks` method.
#[derive(Clone, Debug, Default)]
pub struct AgentServiceListOptions {
    pub context_id: Option<String>,
    pub status: Option<TaskState>,
    pub page_size: Option<u32>,
    pub page_token: Option<String>,
    pub history_length: Option<u32>,
    pub status_timestamp_after: Option<chrono::DateTime<chrono::Utc>>,
    pub include_artifacts: bool,
}

/// Schema-validated official A2A task page. Tasks remain protocol JSON because
/// their schema intentionally omits Acteon's private ownership fields.
#[derive(Clone, Debug)]
pub struct AgentServiceTaskPage {
    pub tasks: Vec<Value>,
    pub next_page_token: String,
    pub page_size: u32,
    pub total_size: u32,
}

/// Authentication material Acteon sends with official A2A push callbacks.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AgentServicePushAuthentication {
    pub scheme: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credentials: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "credentialsRef"
    )]
    pub credentials_ref: Option<acteon_core::SecretRef>,
}

impl std::fmt::Debug for AgentServicePushAuthentication {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AgentServicePushAuthentication")
            .field("scheme", &self.scheme)
            .field(
                "credentials",
                &self.credentials.as_ref().map(|_| "<redacted>"),
            )
            .field("credentials_ref", &self.credentials_ref)
            .finish()
    }
}

/// Input for one exact-agent push notification configuration.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AgentServicePushConfigInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "tokenRef")]
    pub token_ref: Option<acteon_core::SecretRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authentication: Option<AgentServicePushAuthentication>,
}

impl std::fmt::Debug for AgentServicePushConfigInput {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AgentServicePushConfigInput")
            .field("id", &self.id)
            .field("url", &self.url)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .field("token_ref", &self.token_ref)
            .field("authentication", &self.authentication)
            .finish()
    }
}

/// Schema-validated official A2A push configuration.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentServicePushConfig {
    pub id: String,
    pub task_id: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_ref: Option<acteon_core::SecretRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authentication: Option<AgentServicePushAuthentication>,
}

impl std::fmt::Debug for AgentServicePushConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AgentServicePushConfig")
            .field("id", &self.id)
            .field("task_id", &self.task_id)
            .field("url", &self.url)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .field("token_ref", &self.token_ref)
            .field("authentication", &self.authentication)
            .finish()
    }
}

/// One page of exact-agent push configurations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentServicePushConfigPage {
    pub configs: Vec<AgentServicePushConfig>,
    pub next_page_token: String,
}

/// Official A2A JSON-RPC responses received from one governed agent over SSE.
/// The admission source context is host-owned and never appears in a frame.
pub struct AgentServiceA2aStream {
    inner: Pin<Box<dyn Stream<Item = Result<Value, Error>> + Send>>,
    source_context: Option<String>,
    request_id: Value,
}

impl AgentServiceA2aStream {
    /// Opaque admission receipt returned by `SendStreamingMessage`.
    #[must_use]
    pub fn source_context(&self) -> Option<&str> {
        self.source_context.as_deref()
    }

    /// JSON-RPC request id expected on every frame.
    #[must_use]
    pub fn request_id(&self) -> &Value {
        &self.request_id
    }
}

impl Stream for AgentServiceA2aStream {
    type Item = Result<Value, Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.inner.as_mut().poll_next(cx)
    }
}
/// Cancellation acknowledgement with provider finality kept separate.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentServiceStopReceipt {
    pub task: Task,
    pub future_starts_blocked: bool,
    pub cancellation_confirmed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_abort: Option<AgentServiceProviderAbort>,
}

/// Durable peer-send receipt. `Uncertain` never proves remote rejection and
/// must not be retried with a new message identity.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentPeerSendReceipt {
    pub submission_id: String,
    pub status: AgentPeerSendStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum AgentPeerSendStatus {
    Uncertain,
    Accepted { task: Box<Task> },
    Rejected { code: String },
}

/// Durable at-most-once cancellation receipt. `Uncertain` requires task
/// refresh for reconciliation and must never trigger an automatic resend.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentPeerCancelReceipt {
    pub submission_id: String,
    pub cancellation_id: String,
    pub status: AgentPeerCancelStatus,
}

/// Durable at-most-once response to one exact peer input challenge.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentPeerContinuationReceipt {
    pub submission_id: String,
    pub continuation_id: String,
    pub status: AgentPeerContinuationStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum AgentPeerContinuationStatus {
    Uncertain,
    Accepted {
        task: Box<Task>,
        progress_cursor: String,
    },
    Rejected {
        code: String,
    },
}

/// Durable handoff of one exact remote authorization challenge. No credential
/// or verifier evidence is represented by this receipt.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentPeerAuthorizationReceipt {
    pub submission_id: String,
    pub authorization_id: String,
    pub status: AgentPeerAuthorizationStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum AgentPeerAuthorizationStatus {
    Uncertain,
    Resolved {
        task: Box<Task>,
        progress_cursor: String,
    },
    Rejected {
        code: String,
    },
}

/// Safe registry data for model selection. `description_untrusted` must never
/// be interpreted as host instructions, and this option authorizes no send.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentPeerSelectionOption {
    pub agent_id: String,
    pub skill: String,
    pub description_untrusted: Option<String>,
    pub card_version: String,
    pub binding_digest: String,
    pub checked_at_ms: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentPeerDiscoveryResponse {
    peers: Vec<AgentPeerSelectionOption>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum AgentPeerCancelStatus {
    Unsupported,
    Rejected { code: String },
    Uncertain,
    Restricted { task: Box<Task> },
    Reconciled { task: Box<Task> },
}

/// Provider-side intervention remains separate from the durable start fence.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum AgentServiceProviderAbort {
    RestrictedOnly,
    Uncertain { attempt_id: String },
    Reconciled { proof_digest: String },
}

impl AgentServiceProviderAbort {
    fn valid(&self) -> bool {
        match self {
            Self::RestrictedOnly => true,
            Self::Uncertain { attempt_id } => valid_attempt_id(attempt_id),
            Self::Reconciled { proof_digest } => {
                proof_digest.len() == 64
                    && proof_digest
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            }
        }
    }
}

fn valid_attempt_id(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 36
        && [8, 13, 18, 23].into_iter().all(|i| bytes[i] == b'-')
        && bytes[14] == b'5'
        && matches!(bytes[19], b'8' | b'9' | b'a' | b'b')
        && bytes.iter().enumerate().all(|(i, b)| {
            [8, 13, 18, 23].contains(&i) || b.is_ascii_digit() || (b'a'..=b'f').contains(b)
        })
}

fn valid_peer_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 120
        && value.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
}

fn valid_challenge_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 1024
        && value.trim() == value
        && value != "*"
        && !value.chars().any(char::is_control)
}

fn valid_peer_option(option: &AgentPeerSelectionOption, skill: &str) -> bool {
    valid_peer_token(&option.agent_id)
        && valid_peer_token(&option.skill)
        && option.skill == skill
        && option
            .description_untrusted
            .as_ref()
            .is_none_or(|description| description.len() <= 2048)
        && valid_peer_token(&option.card_version)
        && option.binding_digest.len() == 64
        && option
            .binding_digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        && option.checked_at_ms >= 0
}

fn valid_progress_cursor(value: &str) -> bool {
    value.len() <= 512
        && value
            .strip_prefix('"')
            .and_then(|value| value.strip_suffix('"'))
            .is_some_and(|inner| {
                !inner.is_empty()
                    && inner.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':')
                    })
            })
}

fn proto_task_state(state: TaskState) -> &'static str {
    match state {
        TaskState::Submitted => "TASK_STATE_SUBMITTED",
        TaskState::Working => "TASK_STATE_WORKING",
        TaskState::Completed => "TASK_STATE_COMPLETED",
        TaskState::Failed => "TASK_STATE_FAILED",
        TaskState::Canceled => "TASK_STATE_CANCELED",
        TaskState::InputRequired => "TASK_STATE_INPUT_REQUIRED",
        TaskState::AuthRequired => "TASK_STATE_AUTH_REQUIRED",
        TaskState::Rejected => "TASK_STATE_REJECTED",
    }
}

fn parse_agent_service_task_page(value: &Value) -> Result<AgentServiceTaskPage, Error> {
    let object = value.as_object().ok_or_else(|| {
        Error::Deserialization("agent service A2A task page must be an object".into())
    })?;
    if object.keys().any(|key| {
        !matches!(
            key.as_str(),
            "tasks" | "nextPageToken" | "pageSize" | "totalSize"
        )
    }) {
        return Err(Error::Deserialization(
            "agent service A2A task page contains unknown fields".into(),
        ));
    }
    let tasks = object
        .get("tasks")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Deserialization("agent service A2A tasks missing".into()))?;
    let page_size = object
        .get("pageSize")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .filter(|value| (1..=100).contains(value))
        .ok_or_else(|| Error::Deserialization("agent service A2A pageSize invalid".into()))?;
    let total_size = object
        .get("totalSize")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| Error::Deserialization("agent service A2A totalSize invalid".into()))?;
    let next_page_token = object
        .get("nextPageToken")
        .and_then(Value::as_str)
        .filter(|value| value.len() <= 8192)
        .ok_or_else(|| Error::Deserialization("agent service A2A nextPageToken invalid".into()))?;
    let task_count = u32::try_from(tasks.len()).map_err(|_| {
        Error::Deserialization("agent service A2A task page counts are inconsistent".into())
    })?;
    if tasks.len() > page_size as usize || total_size < task_count {
        return Err(Error::Deserialization(
            "agent service A2A task page counts are inconsistent".into(),
        ));
    }
    for task in tasks {
        let Some(task) = task.as_object() else {
            return Err(Error::Deserialization(
                "agent service A2A task must be an object".into(),
            ));
        };
        let id_valid = task
            .get("id")
            .and_then(Value::as_str)
            .is_some_and(|id| !id.is_empty());
        let state_valid = task
            .get("status")
            .and_then(Value::as_object)
            .and_then(|status| status.get("state"))
            .and_then(Value::as_str)
            .is_some_and(|state| {
                matches!(
                    state,
                    "TASK_STATE_SUBMITTED"
                        | "TASK_STATE_WORKING"
                        | "TASK_STATE_COMPLETED"
                        | "TASK_STATE_FAILED"
                        | "TASK_STATE_CANCELED"
                        | "TASK_STATE_INPUT_REQUIRED"
                        | "TASK_STATE_AUTH_REQUIRED"
                        | "TASK_STATE_REJECTED"
                )
            });
        if !id_valid
            || !state_valid
            || task.contains_key("namespace")
            || task.contains_key("tenant")
            || task
                .get("metadata")
                .and_then(Value::as_object)
                .is_some_and(|metadata| metadata.contains_key("acteon_governed_execution"))
        {
            return Err(Error::Deserialization(
                "agent service A2A task projection is invalid".into(),
            ));
        }
    }
    Ok(AgentServiceTaskPage {
        tasks: tasks.clone(),
        next_page_token: next_page_token.into(),
        page_size,
        total_size,
    })
}

fn parse_agent_service_push_config(
    value: &Value,
    task_id: &str,
    config_id: Option<&str>,
) -> Result<AgentServicePushConfig, Error> {
    let config: AgentServicePushConfig = serde_json::from_value(value.clone())
        .map_err(|error| Error::Deserialization(error.to_string()))?;
    if config.id.is_empty()
        || config.task_id != task_id
        || config_id.is_some_and(|expected| config.id != expected)
        || config.url.is_empty()
        || config
            .authentication
            .as_ref()
            .is_some_and(|authentication| {
                authentication.scheme.trim().is_empty()
                    || authentication.scheme.len() > 256
                    || authentication
                        .credentials
                        .as_ref()
                        .is_some_and(|credentials| credentials.len() > 4096)
            })
        || config
            .token
            .as_ref()
            .is_some_and(|token| token.len() > 4096)
    {
        return Err(Error::Deserialization(
            "agent service A2A push configuration is invalid".into(),
        ));
    }
    Ok(config)
}

fn parse_agent_service_push_page(
    value: &Value,
    task_id: &str,
) -> Result<AgentServicePushConfigPage, Error> {
    let object = value.as_object().ok_or_else(|| {
        Error::Deserialization("agent service A2A push page must be an object".into())
    })?;
    if object.len() != 2 || !object.contains_key("configs") || !object.contains_key("nextPageToken")
    {
        return Err(Error::Deserialization(
            "agent service A2A push page fields are invalid".into(),
        ));
    }
    let configs = object
        .get("configs")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Deserialization("agent service A2A configs missing".into()))?
        .iter()
        .map(|config| parse_agent_service_push_config(config, task_id, None))
        .collect::<Result<Vec<_>, _>>()?;
    let next_page_token = object
        .get("nextPageToken")
        .and_then(Value::as_str)
        .filter(|token| token.len() <= 8192)
        .ok_or_else(|| Error::Deserialization("agent service A2A nextPageToken invalid".into()))?;
    Ok(AgentServicePushConfigPage {
        configs,
        next_page_token: next_page_token.into(),
    })
}

impl std::fmt::Debug for AgentServiceReceipt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentServiceReceipt")
            .field("namespace", &self.namespace)
            .field("tenant", &self.tenant)
            .field("agent", &self.agent)
            .field("task_id", &self.task_id)
            .finish_non_exhaustive()
    }
}
impl AgentServiceReceipt {
    #[must_use]
    pub fn task_id(&self) -> &str {
        &self.task_id
    }
    #[must_use]
    pub fn source_context(&self) -> &str {
        &self.source_context
    }
}
fn segment(value: &str) -> Result<String, Error> {
    if matches!(value, "" | "." | "..") {
        return Err(Error::Configuration(
            "invalid agent service path segment".into(),
        ));
    }
    Ok(
        percent_encoding::utf8_percent_encode(value, percent_encoding::NON_ALPHANUMERIC)
            .to_string(),
    )
}
fn valid_source(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 8192
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}
fn task_matches(task: &Task, namespace: &str, tenant: &str, id: Option<&str>) -> bool {
    task.namespace == namespace
        && task.tenant == tenant
        && !task.id.is_empty()
        && id.is_none_or(|id| task.id == id)
}
async fn response_task(response: reqwest::Response) -> Result<Task, Error> {
    if !response.status().is_success() {
        return Err(Error::Http {
            status: response.status().as_u16(),
            message: response
                .text()
                .await
                .map_err(|e| Error::Connection(e.to_string()))?,
        });
    }
    if response
        .headers()
        .get("a2a-version")
        .and_then(|v| v.to_str().ok())
        != Some(A2A_PROTOCOL_VERSION)
    {
        return Err(Error::Deserialization(
            "agent service response version missing or unsupported".into(),
        ));
    }
    response
        .json()
        .await
        .map_err(|e| Error::Deserialization(e.to_string()))
}
