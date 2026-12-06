//! Durable outbound A2A submission through one exact operator-qualified binding.
//!
//! The journal is stored in Acteon's configured [`StateStore`]. A durable intent
//! precedes the external call. Ambiguous delivery is never converted into a
//! rejection or an automatic resend. Explicit replay is available only when the
//! installed adapter qualifies identical-message submission as idempotent.

#![allow(clippy::wildcard_imports)]

mod authorization;
mod cancel;
mod continuation;
mod records;
use records::valid_task_progress;

use super::{ApprovedPeerBinding, ApprovedPeerRegistry, PeerDiscoveryError};
use acteon_core::{
    ExecutionContextReference, TASK_CHALLENGE_ID_METADATA_KEY, Task, TaskMessage, TaskRole,
    TaskState,
};
use acteon_crypto::PayloadEncryptor;
use acteon_governance::{
    AuthorityCoordinator, context::VerifiedExecutionContext, permit::PermitReference,
};
use acteon_state::{CasResult, KeyKind, StateKey, StateStore};
use acteon_time::Clock;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{sync::Arc, time::Duration};
use uuid::Uuid;

pub const PEER_SEND_KIND: &str = "governed_peer_send";
pub const PEER_CANCEL_KIND: &str = "governed_peer_cancel";
pub const PEER_CONTINUATION_KIND: &str = "governed_peer_continuation";
pub const PEER_AUTHORIZATION_KIND: &str = "governed_peer_authorization";
const MAX_RECORD_BYTES: usize = 2 * 1024 * 1024;
const PEER_SEND_SCHEMA: u32 = 2;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum PeerSubmissionCapability {
    #[default]
    AtMostOnce,
    VerifiedIdempotent,
}

#[derive(Debug, Clone)]
pub enum PeerSendDisposition {
    Accepted {
        task: Box<Task>,
        source_context: ExecutionContextReference,
        progress_cursor: Option<String>,
    },
    Rejected {
        code: String,
    },
    Uncertain,
}

/// Result of one remote cancellation delivery. A restriction acknowledges
/// that future starts are fenced without claiming an in-flight effect stopped.
/// Transport failures and unverified responses remain `Uncertain`.
#[derive(Debug, Clone)]
pub enum PeerCancelDisposition {
    Unsupported,
    Rejected { code: String },
    Uncertain,
    Restricted { task: Box<Task> },
    Final { task: Box<Task> },
}

/// Result of delivering one response to an exact remote `InputRequired`
/// challenge. A transport error or response that cannot be bound to the
/// accepted task remains uncertain.
#[derive(Debug, Clone)]
pub enum PeerContinuationDisposition {
    Rejected {
        code: String,
    },
    Uncertain,
    Accepted {
        task: Box<Task>,
        progress_cursor: String,
    },
}

/// Result of asking the remote host to resolve one exact `AuthRequired`
/// challenge. Credentials and verifier evidence remain entirely at the target.
#[derive(Debug, Clone)]
pub enum PeerAuthorizationDisposition {
    Rejected {
        code: String,
    },
    Uncertain,
    Resolved {
        task: Box<Task>,
        progress_cursor: String,
    },
}

pub struct PeerSendRequest<'a> {
    pub endpoint: &'a str,
    pub transport: &'a str,
    pub parent: &'a ExecutionContextReference,
    pub permits: &'a [PermitReference],
    pub message: &'a TaskMessage,
}

/// Host-owned remote observation. The source context and endpoint come from
/// the durable accepted send record, never from a model-facing request.
pub struct PeerTaskRequest<'a> {
    pub endpoint: &'a str,
    pub transport: &'a str,
    pub source_context: &'a ExecutionContextReference,
    pub task_id: &'a str,
    /// Opaque validator last issued by the target for this exact task.
    pub progress_cursor: Option<&'a str>,
}

/// Host-owned continuation request. Every routing and authority-bearing field
/// comes from the accepted send journal. `message` is normalized by the
/// transport to the exact task, context, and active challenge before this call.
pub struct PeerContinuationRequest<'a> {
    pub endpoint: &'a str,
    pub transport: &'a str,
    pub source_context: &'a ExecutionContextReference,
    pub task_id: &'a str,
    pub challenge_id: &'a str,
    pub progress_cursor: Option<&'a str>,
    pub message: &'a TaskMessage,
}

/// Caller content plus the opaque durable submission selector. Authority and
/// remote routing remain host-owned inputs to [`DurablePeerTransport`].
pub struct PeerContinuationInput<'a> {
    pub submission_id: Uuid,
    pub response: &'a TaskMessage,
}

/// Opaque selectors for an authorization already opened by the remote host.
/// The source cannot provide credentials, verifier evidence, or routing data.
pub struct PeerAuthorizationInput<'a> {
    pub submission_id: Uuid,
    pub challenge_id: &'a str,
}

/// Host-owned authorization resolution request derived from the accepted send
/// journal and its exact remote `AuthRequired` snapshot.
pub struct PeerAuthorizationRequest<'a> {
    pub endpoint: &'a str,
    pub transport: &'a str,
    pub source_context: &'a ExecutionContextReference,
    pub task_id: &'a str,
    pub challenge_id: &'a str,
    pub progress_cursor: Option<&'a str>,
}

/// Result of a conditional remote task observation.
#[derive(Debug, Clone)]
pub enum PeerTaskObservation {
    /// The target confirms that the supplied cursor still names its current
    /// authoritative snapshot.
    Unchanged { progress_cursor: String },
    /// The target returned a task snapshot and, when supported, the opaque
    /// cursor that identifies it.
    Updated {
        task: Box<Task>,
        progress_cursor: Option<String>,
    },
}

#[async_trait]
pub trait PeerTransportAdapter: Send + Sync {
    fn revision(&self) -> &str;
    fn binding_digest(&self) -> &str;
    fn submission_capability(&self) -> PeerSubmissionCapability;
    async fn send(
        &self,
        request: PeerSendRequest<'_>,
    ) -> Result<PeerSendDisposition, PeerTransportError>;
    async fn observe_task(
        &self,
        _request: PeerTaskRequest<'_>,
    ) -> Result<PeerTaskObservation, PeerTransportError> {
        Err(PeerTransportError::Unavailable)
    }
    async fn cancel_task(
        &self,
        _request: PeerTaskRequest<'_>,
    ) -> Result<PeerCancelDisposition, PeerTransportError> {
        Ok(PeerCancelDisposition::Unsupported)
    }
    async fn continue_task(
        &self,
        _request: PeerContinuationRequest<'_>,
    ) -> Result<PeerContinuationDisposition, PeerTransportError> {
        Err(PeerTransportError::Unavailable)
    }
    async fn resolve_authorization(
        &self,
        _request: PeerAuthorizationRequest<'_>,
    ) -> Result<PeerAuthorizationDisposition, PeerTransportError> {
        Err(PeerTransportError::Unavailable)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PeerTransportError {
    #[error("invalid qualified peer submission")]
    Invalid,
    #[error("peer submission conflicts with durable intent")]
    Conflict,
    #[error("peer submission authority was refused")]
    Refused,
    #[error("peer submission storage or adapter unavailable")]
    Unavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum SendState {
    Registered,
    Delivering {
        claim_id: Uuid,
    },
    Accepted {
        task: Box<Task>,
        source_context: ExecutionContextReference,
        #[serde(default)]
        progress_cursor: Option<String>,
    },
    Rejected {
        code: String,
    },
    Uncertain,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SendRecord {
    schema: u32,
    submission_id: Uuid,
    binding_digest: String,
    adapter_revision: String,
    capability: PeerSubmissionCapability,
    endpoint: String,
    transport: String,
    parent: ExecutionContextReference,
    permits: Vec<PermitReference>,
    message: TaskMessage,
    message_digest: String,
    created_at_ms: i64,
    state: SendState,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum PeerSendStatus {
    Uncertain,
    Accepted {
        task: Box<Task>,
        source_context: ExecutionContextReference,
    },
    Rejected {
        code: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerSendReceipt {
    pub submission_id: Uuid,
    pub status: PeerSendStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum CancelState {
    Registered,
    Delivering { claim_id: Uuid },
    Unsupported,
    Rejected { code: String },
    Uncertain,
    Restricted { task: Box<Task> },
    Reconciled { task: Box<Task> },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelRecord {
    schema: u32,
    submission_id: Uuid,
    cancellation_id: Uuid,
    binding_digest: String,
    adapter_revision: String,
    endpoint: String,
    transport: String,
    source_context: ExecutionContextReference,
    task_id: String,
    requested_at_ms: i64,
    state: CancelState,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum PeerCancelStatus {
    Unsupported,
    Rejected { code: String },
    Uncertain,
    Restricted { task: Box<Task> },
    Reconciled { task: Box<Task> },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerCancelReceipt {
    pub submission_id: Uuid,
    pub cancellation_id: Uuid,
    pub status: PeerCancelStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum ContinuationState {
    Registered,
    Delivering {
        claim_id: Uuid,
    },
    Rejected {
        code: String,
    },
    Uncertain,
    Accepted {
        task: Box<Task>,
        progress_cursor: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ContinuationRecord {
    schema: u32,
    submission_id: Uuid,
    continuation_id: Uuid,
    binding_digest: String,
    adapter_revision: String,
    endpoint: String,
    transport: String,
    source_context: ExecutionContextReference,
    task_id: String,
    challenge_id: String,
    prior_task: Box<Task>,
    prior_progress_cursor: Option<String>,
    message: TaskMessage,
    message_digest: String,
    requested_at_ms: i64,
    state: ContinuationState,
}

struct AuthorizedContinuation<'a> {
    binding: &'a ApprovedPeerBinding,
    reference: ExecutionContextReference,
    send_key: StateKey,
    send: SendRecord,
    input: PeerContinuationInput<'a>,
}

struct ContinuedTaskProjection<'a> {
    key: &'a StateKey,
    binding: &'a ApprovedPeerBinding,
    parent: &'a ExecutionContextReference,
    continuation: &'a ContinuationRecord,
    continued_task: &'a Task,
    progress_cursor: &'a str,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum AuthorizationState {
    Registered,
    Delivering {
        claim_id: Uuid,
    },
    Rejected {
        code: String,
    },
    Uncertain,
    Resolved {
        task: Box<Task>,
        progress_cursor: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AuthorizationRecord {
    schema: u32,
    submission_id: Uuid,
    authorization_id: Uuid,
    binding_digest: String,
    adapter_revision: String,
    endpoint: String,
    transport: String,
    source_context: ExecutionContextReference,
    task_id: String,
    challenge_id: String,
    prior_task: Box<Task>,
    prior_progress_cursor: Option<String>,
    requested_at_ms: i64,
    state: AuthorizationState,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum PeerAuthorizationStatus {
    Rejected {
        code: String,
    },
    Uncertain,
    Resolved {
        task: Box<Task>,
        progress_cursor: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerAuthorizationReceipt {
    pub submission_id: Uuid,
    pub authorization_id: Uuid,
    pub status: PeerAuthorizationStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum PeerContinuationStatus {
    Rejected {
        code: String,
    },
    Uncertain,
    Accepted {
        task: Box<Task>,
        progress_cursor: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerContinuationReceipt {
    pub submission_id: Uuid,
    pub continuation_id: Uuid,
    pub status: PeerContinuationStatus,
}

pub struct PeerTransportDependencies {
    pub state: Arc<dyn StateStore>,
    pub coordinator: AuthorityCoordinator,
    pub clock: Arc<dyn Clock>,
    pub encryptor: Option<Arc<PayloadEncryptor>>,
}

pub struct DurablePeerTransport {
    dependencies: PeerTransportDependencies,
    adapter: Arc<dyn PeerTransportAdapter>,
    timeout: Duration,
}

fn valid_text(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 1024
        && value.trim() == value
        && value != "*"
        && !value.chars().any(char::is_control)
}

fn valid_endpoint(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 2048
        && value.trim() == value
        && value != "*"
        && !value.chars().any(char::is_control)
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_progress_cursor(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 512
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

fn message_digest(message: &TaskMessage) -> Result<String, PeerTransportError> {
    let value = serde_json::to_value(message).map_err(|_| PeerTransportError::Invalid)?;
    let bytes = crate::plan::canonical_bytes(&value).map_err(|_| PeerTransportError::Invalid)?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn submission_id(
    parent: &ExecutionContextReference,
    binding_digest: &str,
    message: &TaskMessage,
) -> Uuid {
    let identity = serde_json::to_vec(&serde_json::json!({
        "domain":"acteon.peer-send.v1",
        "binding_digest":binding_digest,
        "message_id":message.message_id,
    }))
    .expect("fixed peer submission identity must serialize");
    Uuid::new_v5(&parent.execution_id(), &identity)
}

fn cancellation_id(submission_id: Uuid) -> Uuid {
    Uuid::new_v5(&submission_id, b"acteon.peer-cancel.v1")
}

fn continuation_id(submission_id: Uuid, challenge_id: &str) -> Uuid {
    let identity = serde_json::to_vec(&serde_json::json!({
        "domain":"acteon.peer-continuation.v1",
        "challenge_id":challenge_id,
    }))
    .expect("fixed peer continuation identity must serialize");
    Uuid::new_v5(&submission_id, &identity)
}

fn authorization_id(submission_id: Uuid, challenge_id: &str) -> Uuid {
    let identity = serde_json::to_vec(&serde_json::json!({
        "domain":"acteon.peer-authorization.v1",
        "challenge_id":challenge_id,
    }))
    .expect("fixed peer authorization identity must serialize");
    Uuid::new_v5(&submission_id, &identity)
}

impl DurablePeerTransport {
    pub fn new_trusted(
        dependencies: PeerTransportDependencies,
        adapter: Arc<dyn PeerTransportAdapter>,
        timeout: Duration,
    ) -> Result<Self, PeerTransportError> {
        if timeout.is_zero()
            || !valid_text(adapter.revision())
            || !valid_digest(adapter.binding_digest())
        {
            return Err(PeerTransportError::Invalid);
        }
        Ok(Self {
            dependencies,
            adapter,
            timeout,
        })
    }

    pub async fn submit(
        &self,
        registry: &ApprovedPeerRegistry,
        agent_id: &str,
        skill: &str,
        parent: &VerifiedExecutionContext,
        permits: &[PermitReference],
        message: &TaskMessage,
    ) -> Result<PeerSendReceipt, PeerTransportError> {
        let (binding, record) = self
            .prepare(registry, agent_id, skill, parent, permits, message)
            .await?;
        let key = Self::key(&record);
        let created = self
            .dependencies
            .state
            .check_and_set(&key, &self.encode(&record)?, None)
            .await
            .map_err(|_| PeerTransportError::Unavailable)?;
        if !created {
            return self.observe_record(&key, &record).await;
        }
        self.claim_and_send(&key, record, binding, false).await
    }

    /// Observe an existing journal entry after repeating all current binding and
    /// source-authority checks. This never creates an intent or calls an adapter.
    pub async fn observe(
        &self,
        registry: &ApprovedPeerRegistry,
        agent_id: &str,
        skill: &str,
        parent: &VerifiedExecutionContext,
        permits: &[PermitReference],
        message: &TaskMessage,
    ) -> Result<PeerSendReceipt, PeerTransportError> {
        let (_, expected) = self
            .prepare(registry, agent_id, skill, parent, permits, message)
            .await?;
        self.observe_record(&Self::key(&expected), &expected).await
    }

    /// Explicitly recover an ambiguous submission. This may issue another
    /// network call only for an adapter whose exact binding guarantees replay of
    /// the same message identity returns the original remote acceptance.
    pub async fn replay_idempotent(
        &self,
        registry: &ApprovedPeerRegistry,
        agent_id: &str,
        skill: &str,
        parent: &VerifiedExecutionContext,
        permits: &[PermitReference],
        message: &TaskMessage,
    ) -> Result<PeerSendReceipt, PeerTransportError> {
        if self.adapter.submission_capability() != PeerSubmissionCapability::VerifiedIdempotent {
            return Err(PeerTransportError::Refused);
        }
        let (binding, expected) = self
            .prepare(registry, agent_id, skill, parent, permits, message)
            .await?;
        let key = Self::key(&expected);
        let (current, _) = self
            .load_versioned(&key)
            .await?
            .ok_or(PeerTransportError::Conflict)?;
        self.same_intent(&current, &expected)?;
        match current.state {
            SendState::Accepted { .. } | SendState::Rejected { .. } => Ok(Self::receipt(&current)),
            SendState::Registered | SendState::Delivering { .. } | SendState::Uncertain => {
                self.claim_and_send(&key, current, binding, true).await
            }
        }
    }

    /// Refresh a previously accepted remote task. The submission id is only a
    /// journal lookup: current source authority and the exact installed binding
    /// are rechecked before any network request. Failed observation never
    /// downgrades or erases the last durable remote task snapshot.
    pub async fn refresh_task(
        &self,
        registry: &ApprovedPeerRegistry,
        agent_id: &str,
        skill: &str,
        parent: &VerifiedExecutionContext,
        permits: &[PermitReference],
        submission_id: Uuid,
    ) -> Result<PeerSendReceipt, PeerTransportError> {
        let binding = registry
            .bindings
            .get(&(agent_id.into(), skill.into()))
            .ok_or(PeerTransportError::Refused)?;
        if binding.digest() != self.adapter.binding_digest()
            || registry
                .inspect_binding(binding, self.dependencies.clock.as_ref())
                .await
                .map_err(|error| Self::discovery_error(&error))?
                .is_none()
        {
            return Err(PeerTransportError::Refused);
        }
        binding
            .check_source(
                &self.dependencies.coordinator,
                parent,
                permits,
                self.dependencies.clock.as_ref(),
            )
            .await
            .map_err(|_| PeerTransportError::Refused)?;
        let reference = parent
            .reference()
            .map_err(|_| PeerTransportError::Invalid)?;
        let key = StateKey::new(
            reference.namespace(),
            reference.tenant(),
            KeyKind::Custom(PEER_SEND_KIND.into()),
            submission_id.to_string(),
        );
        let (record, version) = self
            .load_versioned(&key)
            .await?
            .ok_or(PeerTransportError::Conflict)?;
        self.authorize_existing(&record, binding, &reference, submission_id)?;
        let SendState::Accepted {
            task: current,
            source_context,
            progress_cursor,
        } = &record.state
        else {
            return Ok(Self::receipt(&record));
        };
        if current.status.state.is_terminal() {
            return Ok(Self::receipt(&record));
        }
        let observed = tokio::time::timeout(
            self.timeout,
            self.adapter.observe_task(PeerTaskRequest {
                endpoint: &record.endpoint,
                transport: &record.transport,
                source_context,
                task_id: &current.id,
                progress_cursor: progress_cursor.as_deref(),
            }),
        )
        .await
        .map_err(|_| PeerTransportError::Unavailable)??;
        let Some(refreshed) = Self::apply_task_observation(&record, observed)? else {
            return Ok(Self::receipt(&record));
        };
        let encoded = self
            .encode(&refreshed)
            .map_err(|_| PeerTransportError::Unavailable)?;
        match self
            .dependencies
            .state
            .compare_and_swap(&key, version, &encoded, None)
            .await
            .map_err(|_| PeerTransportError::Unavailable)?
        {
            CasResult::Ok => Ok(Self::receipt(&refreshed)),
            CasResult::Conflict { .. } => {
                let (current, _) = self
                    .load_versioned(&key)
                    .await?
                    .ok_or(PeerTransportError::Conflict)?;
                self.authorize_existing(&current, binding, &reference, submission_id)?;
                Ok(Self::receipt(&current))
            }
        }
    }

    async fn prepare<'a>(
        &self,
        registry: &'a ApprovedPeerRegistry,
        agent_id: &str,
        skill: &str,
        parent: &VerifiedExecutionContext,
        permits: &[PermitReference],
        message: &TaskMessage,
    ) -> Result<(&'a ApprovedPeerBinding, SendRecord), PeerTransportError> {
        message
            .validate()
            .map_err(|_| PeerTransportError::Invalid)?;
        if message.task_id.is_some()
            || permits.is_empty()
            || !Arc::ptr_eq(&self.dependencies.state, &registry.state)
        {
            return Err(PeerTransportError::Invalid);
        }
        let binding = registry
            .bindings
            .get(&(agent_id.into(), skill.into()))
            .ok_or(PeerTransportError::Refused)?;
        if binding.digest() != self.adapter.binding_digest()
            || registry
                .inspect_binding(binding, self.dependencies.clock.as_ref())
                .await
                .map_err(|error| Self::discovery_error(&error))?
                .is_none()
        {
            return Err(PeerTransportError::Refused);
        }
        binding
            .check_source(
                &self.dependencies.coordinator,
                parent,
                permits,
                self.dependencies.clock.as_ref(),
            )
            .await
            .map_err(|_| PeerTransportError::Refused)?;
        let reference = parent
            .reference()
            .map_err(|_| PeerTransportError::Invalid)?;
        let digest = message_digest(message)?;
        let mut selected = permits.to_vec();
        selected.sort_by(|a, b| a.id.cmp(&b.id));
        let created_at_ms = self.dependencies.clock.now().timestamp_millis();
        if created_at_ms < 0 {
            return Err(PeerTransportError::Invalid);
        }
        Ok((
            binding,
            SendRecord {
                schema: PEER_SEND_SCHEMA,
                submission_id: submission_id(&reference, binding.digest(), message),
                binding_digest: binding.digest().into(),
                adapter_revision: self.adapter.revision().into(),
                capability: self.adapter.submission_capability(),
                endpoint: binding.endpoint().into(),
                transport: binding.transport().into(),
                parent: reference,
                permits: selected,
                message: message.clone(),
                message_digest: digest,
                created_at_ms,
                state: SendState::Registered,
            },
        ))
    }

    fn discovery_error(error: &PeerDiscoveryError) -> PeerTransportError {
        match error {
            PeerDiscoveryError::Binding | PeerDiscoveryError::Capacity => {
                PeerTransportError::Refused
            }
            PeerDiscoveryError::Unavailable | PeerDiscoveryError::Authority(_) => {
                PeerTransportError::Unavailable
            }
        }
    }

    fn key(record: &SendRecord) -> StateKey {
        StateKey::new(
            record.parent.namespace(),
            record.parent.tenant(),
            KeyKind::Custom(PEER_SEND_KIND.into()),
            record.submission_id.to_string(),
        )
    }

    fn cancel_key(parent: &ExecutionContextReference, cancellation_id: Uuid) -> StateKey {
        StateKey::new(
            parent.namespace(),
            parent.tenant(),
            KeyKind::Custom(PEER_CANCEL_KIND.into()),
            cancellation_id.to_string(),
        )
    }

    fn continuation_key(parent: &ExecutionContextReference, continuation_id: Uuid) -> StateKey {
        StateKey::new(
            parent.namespace(),
            parent.tenant(),
            KeyKind::Custom(PEER_CONTINUATION_KIND.into()),
            continuation_id.to_string(),
        )
    }

    fn authorization_key(parent: &ExecutionContextReference, authorization_id: Uuid) -> StateKey {
        StateKey::new(
            parent.namespace(),
            parent.tenant(),
            KeyKind::Custom(PEER_AUTHORIZATION_KIND.into()),
            authorization_id.to_string(),
        )
    }

    async fn claim_and_send(
        &self,
        key: &StateKey,
        expected: SendRecord,
        binding: &ApprovedPeerBinding,
        replay: bool,
    ) -> Result<PeerSendReceipt, PeerTransportError> {
        let (current, version) = self
            .load_versioned(key)
            .await?
            .ok_or(PeerTransportError::Unavailable)?;
        self.same_intent(&current, &expected)?;
        if !replay && !matches!(current.state, SendState::Registered) {
            return Ok(Self::receipt(&current));
        }
        if replay
            && self.adapter.submission_capability() != PeerSubmissionCapability::VerifiedIdempotent
        {
            return Err(PeerTransportError::Refused);
        }
        let mut claimed = current.clone();
        claimed.schema = PEER_SEND_SCHEMA;
        claimed.state = SendState::Delivering {
            claim_id: Uuid::new_v4(),
        };
        match self
            .dependencies
            .state
            .compare_and_swap(key, version, &self.encode(&claimed)?, None)
            .await
            .map_err(|_| PeerTransportError::Unavailable)?
        {
            CasResult::Ok => {}
            CasResult::Conflict { .. } => return self.observe_record(key, &expected).await,
        }
        let disposition = tokio::time::timeout(
            self.timeout,
            self.adapter.send(PeerSendRequest {
                endpoint: binding.endpoint(),
                transport: binding.transport(),
                parent: &claimed.parent,
                permits: &claimed.permits,
                message: &claimed.message,
            }),
        )
        .await;
        let state = match disposition {
            Ok(Ok(PeerSendDisposition::Accepted {
                task,
                source_context,
                progress_cursor,
            })) if task.validate().is_ok()
                && task.namespace == claimed.parent.namespace()
                && task.tenant == claimed.parent.tenant()
                && source_context == claimed.parent
                && progress_cursor.as_deref().is_none_or(valid_progress_cursor) =>
            {
                SendState::Accepted {
                    task,
                    source_context,
                    progress_cursor,
                }
            }
            Ok(Ok(PeerSendDisposition::Rejected { code })) if valid_text(&code) => {
                SendState::Rejected { code }
            }
            _ => SendState::Uncertain,
        };
        let mut settled = claimed.clone();
        settled.state = state;
        match self
            .dependencies
            .state
            .compare_and_swap(key, version + 1, &self.encode(&settled)?, None)
            .await
            .map_err(|_| PeerTransportError::Unavailable)?
        {
            CasResult::Ok => Ok(Self::receipt(&settled)),
            CasResult::Conflict { .. } => self.observe_record(key, &expected).await,
        }
    }

    async fn observe_record(
        &self,
        key: &StateKey,
        expected: &SendRecord,
    ) -> Result<PeerSendReceipt, PeerTransportError> {
        let (record, _) = self
            .load_versioned(key)
            .await?
            .ok_or(PeerTransportError::Unavailable)?;
        self.same_intent(&record, expected)?;
        Ok(Self::receipt(&record))
    }

    async fn persist_final_task(
        &self,
        key: &StateKey,
        binding: &ApprovedPeerBinding,
        parent: &ExecutionContextReference,
        submission_id: Uuid,
        final_task: &Task,
    ) -> Result<(), PeerTransportError> {
        for _ in 0..16 {
            let (current, version) = self
                .load_versioned(key)
                .await?
                .ok_or(PeerTransportError::Conflict)?;
            self.authorize_existing(&current, binding, parent, submission_id)?;
            let SendState::Accepted {
                task,
                source_context,
                progress_cursor: _,
            } = &current.state
            else {
                return Err(PeerTransportError::Conflict);
            };
            if serde_json::to_value(task).map_err(|_| PeerTransportError::Unavailable)?
                == serde_json::to_value(final_task).map_err(|_| PeerTransportError::Unavailable)?
            {
                return Ok(());
            }
            if !final_task.status.state.is_terminal() || !valid_task_progress(task, final_task) {
                return Err(PeerTransportError::Unavailable);
            }
            let mut next = current.clone();
            next.schema = PEER_SEND_SCHEMA;
            next.state = SendState::Accepted {
                task: Box::new(final_task.clone()),
                source_context: source_context.clone(),
                // The cancellation response carries a newer task snapshot but
                // no observation validator. The prior cursor names the
                // pre-cancel representation and must not be retained.
                progress_cursor: None,
            };
            let encoded = self
                .encode(&next)
                .map_err(|_| PeerTransportError::Unavailable)?;
            if matches!(
                self.dependencies
                    .state
                    .compare_and_swap(key, version, &encoded, None)
                    .await
                    .map_err(|_| PeerTransportError::Unavailable)?,
                CasResult::Ok
            ) {
                return Ok(());
            }
        }
        Err(PeerTransportError::Unavailable)
    }
}
