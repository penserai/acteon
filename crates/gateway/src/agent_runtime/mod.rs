//! Durable individual-agent task execution on the existing governed provider boundary.
//!
//! This trusted host adapter accepts an already authenticated, signed recipient
//! context. It is not an A2A codec or permission to send a network request.
#![allow(clippy::wildcard_imports)]

mod accept;
mod operations;

use std::sync::Arc;

use acteon_core::{
    Action, ActionOutcome, Artifact, ExecutionContextReference, StreamEvent,
    TASK_CHALLENGE_ID_METADATA_KEY, Task, TaskAuthorizationRequirement, TaskMessage, TaskPart,
    TaskRole, TaskState,
};
use acteon_executor::{
    ExecutorConfig,
    delegation::ApprovedPeerBinding,
    governed::{
        BoundProvider, GovernedProviderError, GovernedProviderExecutor, GovernedProviderReceipt,
        GovernedProviderStatus, federated_execution_reference, governed_provider_input_digest,
    },
};
use acteon_governance::{
    AuthorityChange, AuthorityCoordinator, CoordinationError, RootBudgetLimits,
    context::{
        ChildContextAdmission, ContextError, ExecutionContextHandle, TrustedContextStore,
        VerifiedExecutionContext,
    },
    federation::SignedFederationInvocation,
    permit::{PermitReference, matches_effect, permit_revision_tag},
};
use acteon_state::{CasResult, KeyKind, StateError, StateKey, StateStore};
use acteon_time::Clock;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{TaskAuthorizationVerifier, TaskEngine, TaskEngineError, TaskScope};

pub const ACCEPTANCE_KIND: &str = "governed_agent_task_acceptance";
pub const CONTINUATION_KIND: &str = "governed_agent_task_continuation";
pub const GOVERNED_TASK_METADATA_KEY: &str = "acteon_governed_execution";
const MAX_ACCEPTANCE_BYTES: usize = 2 * 1024 * 1024;
const MAX_CONTINUATION_CAS_ATTEMPTS: usize = 16;

pub struct AgentRuntimeDependencies {
    pub state: Arc<dyn StateStore>,
    pub coordinator: AuthorityCoordinator,
    pub contexts: Arc<TrustedContextStore>,
    pub clock: Arc<dyn Clock>,
    pub stream_tx: Option<tokio::sync::broadcast::Sender<StreamEvent>>,
    pub audit: Option<Arc<dyn acteon_audit::store::AuditStore>>,
    pub encryptor: Option<Arc<acteon_crypto::PayloadEncryptor>>,
}

/// Identify accepted governed work from its durable journal, including when a
/// task projection is missing or its display metadata has been damaged. This
/// observation supplies no authority to inspect or mutate the task itself.
pub async fn is_governed_agent_task(
    state: &dyn StateStore,
    namespace: &str,
    tenant: &str,
    task_id: &str,
) -> Result<bool, StateError> {
    state
        .get(&StateKey::new(
            namespace,
            tenant,
            KeyKind::Custom(ACCEPTANCE_KIND.into()),
            task_id,
        ))
        .await
        .map(|value| value.is_some())
}

#[derive(Debug, thiserror::Error)]
pub enum AgentRuntimeError {
    #[error("agent runtime input or binding is invalid")]
    Invalid,
    #[error("agent task conflicts with its original accepted work")]
    Conflict,
    #[error("accepted agent task is missing")]
    Missing,
    #[error(transparent)]
    State(#[from] StateError),
    #[error(transparent)]
    Context(#[from] ContextError),
    #[error(transparent)]
    Authority(#[from] CoordinationError),
    #[error(transparent)]
    Execution(#[from] GovernedProviderError),
    #[error(transparent)]
    Task(#[from] TaskEngineError),
    #[error(transparent)]
    Encoding(#[from] serde_json::Error),
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Acceptance {
    schema: u32,
    binding_digest: String,
    reference: ExecutionContextReference,
    permits: Vec<PermitReference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    federation_invocation: Option<SignedFederationInvocation>,
    action: Action,
    initial_task: Task,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    initial_push_configs: Vec<acteon_core::TaskPushNotificationConfig>,
}

#[derive(Deserialize)]
struct AcceptanceRoutingHint {
    binding_digest: String,
    #[serde(default)]
    federation_invocation: Option<serde_json::Value>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Continuation {
    schema: u32,
    binding_digest: String,
    task_id: uuid::Uuid,
    challenge_id: String,
    parent: ExecutionContextReference,
    predecessor: ExecutionContextReference,
    child_handle: ExecutionContextHandle,
    child_execution_id: uuid::Uuid,
    limits: RootBudgetLimits,
    permits: Vec<PermitReference>,
    prior_task: Task,
    response_digest: String,
    response: TaskMessage,
    action: Action,
    state: ContinuationState,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "status", deny_unknown_fields)]
enum ContinuationState {
    Registered,
    Admitted {
        reference: ExecutionContextReference,
    },
}

struct CurrentOperation<'a> {
    reference: &'a ExecutionContextReference,
    action: &'a Action,
}

fn initial_push_configs_match(
    left: &[acteon_core::TaskPushNotificationConfig],
    right: &[acteon_core::TaskPushNotificationConfig],
) -> Result<bool, serde_json::Error> {
    pub(super) fn stable_projection(
        configs: &[acteon_core::TaskPushNotificationConfig],
    ) -> Result<Vec<serde_json::Value>, serde_json::Error> {
        configs
            .iter()
            .map(|config| {
                let mut value = serde_json::to_value(config)?;
                if let Some(object) = value.as_object_mut() {
                    object.remove("createdAt");
                    object.remove("updatedAt");
                }
                Ok(value)
            })
            .collect()
    }
    Ok(stable_projection(left)? == stable_projection(right)?)
}

fn normalize_initial_push_configs(
    mut configs: Vec<acteon_core::TaskPushNotificationConfig>,
    task: &Task,
) -> Result<Vec<acteon_core::TaskPushNotificationConfig>, AgentRuntimeError> {
    configs.sort_by(|left, right| left.id.cmp(&right.id));
    if configs.windows(2).any(|pair| pair[0].id == pair[1].id) {
        return Err(AgentRuntimeError::Invalid);
    }
    for config in &configs {
        config.validate().map_err(|_| AgentRuntimeError::Invalid)?;
        if config.task_id != task.id
            || config.namespace != task.namespace
            || config.tenant != task.tenant
            || config.created_at > config.updated_at
        {
            return Err(AgentRuntimeError::Invalid);
        }
    }
    Ok(configs)
}

fn decrypt_durable_raw<'a>(
    raw: &'a str,
    encryptor: Option<&acteon_crypto::PayloadEncryptor>,
) -> Result<std::borrow::Cow<'a, str>, AgentRuntimeError> {
    if let Some(enc) = encryptor {
        let plain = enc
            .decrypt_str(raw)
            .map_err(|_| AgentRuntimeError::Invalid)?;
        if plain.len() > MAX_ACCEPTANCE_BYTES {
            return Err(AgentRuntimeError::Invalid);
        }
        Ok(std::borrow::Cow::Owned(plain))
    } else if raw.trim_start().starts_with("ENC[") {
        Err(AgentRuntimeError::Invalid)
    } else {
        if raw.len() > MAX_ACCEPTANCE_BYTES {
            return Err(AgentRuntimeError::Invalid);
        }
        Ok(std::borrow::Cow::Borrowed(raw))
    }
}

/// Read the bounded binding selector used by a trusted recovery host. This is
/// only a routing hint; the selected runtime must decode and verify the complete
/// immutable acceptance before returning data or starting an effect.
pub fn accepted_agent_binding_digest(raw: &str) -> Result<String, AgentRuntimeError> {
    accepted_agent_binding_digest_with_encryptor(raw, None)
}

/// Decrypt (when encrypted at rest) and read the bounded binding selector.
pub fn accepted_agent_binding_digest_with_encryptor(
    raw: &str,
    encryptor: Option<&acteon_crypto::PayloadEncryptor>,
) -> Result<String, AgentRuntimeError> {
    let plain = decrypt_durable_raw(raw, encryptor)?;
    let hint: AcceptanceRoutingHint = serde_json::from_str(&plain)?;
    if hint.binding_digest.len() != 64
        || !hint
            .binding_digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(AgentRuntimeError::Invalid);
    }
    Ok(hint.binding_digest)
}

/// Federation acceptances require a fresh authenticated peer request before
/// any unregistered provider attempt. Recovery drivers use this routing hint to
/// skip them; the selected runtime still verifies the complete journal.
pub fn accepted_agent_requires_federation_authentication(
    raw: &str,
) -> Result<bool, AgentRuntimeError> {
    accepted_agent_requires_federation_authentication_with_encryptor(raw, None)
}

/// Decrypt (when encrypted at rest) and read the federation routing hint.
pub fn accepted_agent_requires_federation_authentication_with_encryptor(
    raw: &str,
    encryptor: Option<&acteon_crypto::PayloadEncryptor>,
) -> Result<bool, AgentRuntimeError> {
    let plain = decrypt_durable_raw(raw, encryptor)?;
    let hint: AcceptanceRoutingHint = serde_json::from_str(&plain)?;
    Ok(hint.federation_invocation.is_some())
}

/// An individual agent bound to one qualified provider operation. Other runtime
/// families (chains, workers, external runtimes) need their own adapters.
/// Requests cannot select providers, endpoints, executing identities, or plans.
pub struct AgentProviderRuntime {
    dependencies: AgentRuntimeDependencies,
    binding: ApprovedPeerBinding,
    bound: BoundProvider,
    executor: GovernedProviderExecutor,
    tasks: TaskEngine,
}

pub struct AgentTaskReceipt {
    pub task: Task,
    pub execution: Option<GovernedProviderReceipt>,
    /// Durable coordinator restriction, independent of provider outcome.
    pub future_starts_blocked: bool,
    /// A response intent exists and recovery may need to move a still-paused
    /// task into its governed continuation execution.
    pub continuation_pending: bool,
}

/// Acknowledgement of a restrictive control write, not a provider abort.
#[derive(Serialize)]
pub struct AgentTaskStopReceipt {
    pub task: Task,
    pub future_starts_blocked: bool,
    /// True only when durable evidence proves that this Task has no remaining
    /// provider effect: either no attempt was registered before the fence or a
    /// qualified reconciliation receipt proved no effect.
    pub cancellation_confirmed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_abort: Option<acteon_executor::governed::abort::ProviderAbortStatus>,
}

impl AgentProviderRuntime {
    pub fn new_trusted(
        dependencies: AgentRuntimeDependencies,
        binding: ApprovedPeerBinding,
        bound: BoundProvider,
        settings: ExecutorConfig,
    ) -> Result<Self, AgentRuntimeError> {
        let plan = binding.service_plan().ok_or(AgentRuntimeError::Invalid)?;
        let provider_effects = plan
            .direct_effects()
            .iter()
            .filter(|effect| matches_effect(effect, bound.effect()))
            .count();
        if bound.catalog_version().is_none()
            || provider_effects != 1
            || plan.direct_effects().iter().any(|effect| {
                !matches_effect(effect, bound.effect())
                    && effect.operation != "agent.invoke"
                    && effect.operation != "federation.export"
            })
        {
            return Err(AgentRuntimeError::Invalid);
        }
        let executor = GovernedProviderExecutor::new(
            dependencies.state.clone(),
            dependencies.coordinator.clone(),
            dependencies.contexts.clone(),
            bound.clone(),
            settings,
            dependencies.clock.clone(),
            dependencies.encryptor.clone(),
        )?
        .require_credential_authority();
        let mut tasks =
            TaskEngine::new(dependencies.state.clone()).with_clock(dependencies.clock.clone());
        if let Some(audit) = dependencies.audit.clone() {
            tasks = tasks.with_audit(audit);
        }
        if let Some(stream_tx) = dependencies.stream_tx.clone() {
            tasks = tasks.with_stream_tx(stream_tx);
        }
        Ok(Self {
            dependencies,
            binding,
            bound,
            executor,
            tasks,
        })
    }

    /// Install a host-qualified provider abort adapter and matching finality
    /// verifier before sharing this runtime. The adapter can request an abort;
    /// only the verifier can establish provider finality.
    pub fn with_trusted_provider_abort(
        mut self,
        adapter: Arc<dyn acteon_executor::governed::abort::ProviderAbortAdapter>,
        verifier: Arc<
            dyn acteon_executor::governed::reconciliation::ProviderReconciliationVerifier,
        >,
    ) -> Result<Self, AgentRuntimeError> {
        self.executor = self
            .executor
            .with_trusted_reconciliation_verifier(verifier)?
            .with_trusted_abort_adapter(adapter)?;
        Ok(self)
    }

    /// Fixed message-to-provider mapping, v1. The complete validated message is
    /// data; labels, metadata and text never select authority or the provider binding.
    /// The host must qualify how the bound provider interprets message content.
    /// Authenticate recipient admission against this action's semantic digest.
    pub fn prepare_message(&self, message: &TaskMessage) -> Result<Action, AgentRuntimeError> {
        message.validate().map_err(|_| AgentRuntimeError::Invalid)?;
        if message.task_id.is_some() {
            return Err(AgentRuntimeError::Invalid);
        }
        let value = serde_json::to_value(message)?;
        if serde_json::to_vec(&value)?.len() > MAX_ACCEPTANCE_BYTES / 2 {
            return Err(AgentRuntimeError::Invalid);
        }
        let resource = self.binding.agent_resource();
        Ok(Action::new(
            resource.namespace(),
            resource.tenant(),
            self.bound.provider_name(),
            self.bound.action_type(),
            serde_json::json!({"a2a_message":value}),
        ))
    }

    pub(super) fn key(&self, id: uuid::Uuid) -> StateKey {
        let resource = self.binding.agent_resource();
        StateKey::new(
            resource.namespace(),
            resource.tenant(),
            KeyKind::Custom(ACCEPTANCE_KIND.into()),
            id.to_string(),
        )
    }

    pub(super) fn continuation_key(&self, id: uuid::Uuid) -> StateKey {
        let resource = self.binding.agent_resource();
        StateKey::new(
            resource.namespace(),
            resource.tenant(),
            KeyKind::Custom(CONTINUATION_KIND.into()),
            id.to_string(),
        )
    }

    pub(super) fn continuation_execution_id(task_id: uuid::Uuid, challenge_id: &str) -> uuid::Uuid {
        uuid::Uuid::new_v5(&task_id, challenge_id.as_bytes())
    }

    pub(super) fn message_digest(message: &TaskMessage) -> Result<String, AgentRuntimeError> {
        fn canonical(value: serde_json::Value) -> serde_json::Value {
            match value {
                serde_json::Value::Object(map) => serde_json::Value::Object(
                    map.into_iter()
                        .map(|(key, value)| (key, canonical(value)))
                        .collect(),
                ),
                serde_json::Value::Array(values) => {
                    serde_json::Value::Array(values.into_iter().map(canonical).collect())
                }
                scalar => scalar,
            }
        }
        let value = canonical(serde_json::to_value(message)?);
        Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(&value)?)))
    }

    pub(super) fn prepare_continuation_action(
        &self,
        task: &Task,
        challenge_id: &str,
        response: &TaskMessage,
    ) -> Result<Action, AgentRuntimeError> {
        if response.role != TaskRole::User
            || response.task_id.as_deref() != Some(task.id.as_str())
            || response.context_id != task.context_id
            || response
                .metadata
                .get(TASK_CHALLENGE_ID_METADATA_KEY)
                .and_then(serde_json::Value::as_str)
                != Some(challenge_id)
        {
            return Err(AgentRuntimeError::Invalid);
        }
        response
            .validate_in_task(&task.id)
            .map_err(|_| AgentRuntimeError::Invalid)?;
        if task
            .history
            .iter()
            .any(|message| message.message_id == response.message_id)
        {
            return Err(AgentRuntimeError::Conflict);
        }
        let mut history = task.history.clone();
        history.push(response.clone());
        let payload = serde_json::json!({
            "a2a_message": response,
            "a2a_history": history,
            "a2a_continuation": {
                "taskId": task.id,
                "contextId": task.context_id,
                "challengeId": challenge_id,
            },
        });
        if serde_json::to_vec(&payload)?.len() > MAX_ACCEPTANCE_BYTES / 2 {
            return Err(AgentRuntimeError::Invalid);
        }
        let resource = self.binding.agent_resource();
        Ok(Action::new(
            resource.namespace(),
            resource.tenant(),
            self.bound.provider_name(),
            self.bound.action_type(),
            payload,
        ))
    }

    pub(super) fn encode_durable(&self, plaintext: String) -> Result<String, AgentRuntimeError> {
        if plaintext.len() > MAX_ACCEPTANCE_BYTES {
            return Err(AgentRuntimeError::Invalid);
        }
        if let Some(enc) = &self.dependencies.encryptor {
            enc.encrypt_str(&plaintext)
                .map_err(|_| AgentRuntimeError::Invalid)
        } else {
            Ok(plaintext)
        }
    }

    fn decode_continuation(
        &self,
        raw: &str,
        accepted: &Acceptance,
    ) -> Result<Continuation, AgentRuntimeError> {
        let plain = decrypt_durable_raw(raw, self.dependencies.encryptor.as_deref())?;
        let continuation: Continuation = serde_json::from_str(&plain)?;
        let expected_child =
            Self::continuation_execution_id(continuation.task_id, &continuation.challenge_id);
        let expected_predecessor = continuation
            .prior_task
            .history
            .iter()
            .rev()
            .find_map(|message| {
                (message.role == TaskRole::User)
                    .then(|| {
                        message
                            .metadata
                            .get(TASK_CHALLENGE_ID_METADATA_KEY)
                            .and_then(serde_json::Value::as_str)
                    })
                    .flatten()
            })
            .map_or(accepted.reference.execution_id(), |challenge| {
                Self::continuation_execution_id(continuation.task_id, challenge)
            });
        if continuation.schema != 1
            || continuation.binding_digest != self.binding.digest()
            || continuation.task_id != accepted.reference.execution_id()
            || continuation.prior_task.id != continuation.task_id.to_string()
            || continuation.prior_task.namespace != accepted.reference.namespace()
            || continuation.prior_task.tenant != accepted.reference.tenant()
            || continuation.prior_task.status.state != TaskState::InputRequired
            || continuation.prior_task.pending_approval_id.as_deref()
                != Some(continuation.challenge_id.as_str())
            || continuation.child_execution_id != expected_child
            || continuation.parent.namespace() != accepted.reference.namespace()
            || continuation.parent.tenant() != accepted.reference.tenant()
            || continuation.parent.principal() != accepted.reference.principal()
            || continuation.parent != accepted.reference
            || continuation.predecessor.execution_id() != expected_predecessor
            || continuation.predecessor.namespace() != accepted.reference.namespace()
            || continuation.predecessor.tenant() != accepted.reference.tenant()
            || continuation.predecessor.principal() != accepted.reference.principal()
            || continuation.response_digest != Self::message_digest(&continuation.response)?
            || continuation.permits != accepted.permits
            || continuation.action.provider.as_str() != self.bound.provider_name()
            || continuation.action.action_type != self.bound.action_type()
            || governed_provider_input_digest(&continuation.action)?
                != governed_provider_input_digest(&self.prepare_continuation_action(
                    &continuation.prior_task,
                    &continuation.challenge_id,
                    &continuation.response,
                )?)?
        {
            return Err(AgentRuntimeError::Conflict);
        }
        continuation
            .prior_task
            .validate()
            .map_err(|_| AgentRuntimeError::Invalid)?;
        TaskEngine::validate_governed_projection(&continuation.prior_task, &accepted.initial_task)
            .map_err(TaskEngineError::from)?;
        permit_revision_tag(&continuation.permits)?;
        if let ContinuationState::Admitted { reference } = &continuation.state
            && (reference.execution_id() != continuation.child_execution_id
                || reference.principal() != accepted.reference.principal()
                || reference.namespace() != accepted.reference.namespace()
                || reference.tenant() != accepted.reference.tenant()
                || reference.request_digest()
                    != governed_provider_input_digest(&continuation.action)?)
        {
            return Err(AgentRuntimeError::Conflict);
        }
        Ok(continuation)
    }

    async fn load_continuation_versioned(
        &self,
        accepted: &Acceptance,
    ) -> Result<Option<(Continuation, u64)>, AgentRuntimeError> {
        self.dependencies
            .state
            .get_versioned(&self.continuation_key(accepted.reference.execution_id()))
            .await?
            .map(|(raw, version)| Ok((self.decode_continuation(&raw, accepted)?, version)))
            .transpose()
    }

    fn decode(&self, raw: &str) -> Result<Acceptance, AgentRuntimeError> {
        let plain = decrypt_durable_raw(raw, self.dependencies.encryptor.as_deref())?;
        let accepted: Acceptance = serde_json::from_str(&plain)?;
        if accepted.schema != 1
            || accepted.binding_digest != self.binding.digest()
            || accepted.reference.principal() != self.binding.target()
            || accepted.reference.namespace() != self.binding.agent_resource().namespace()
            || accepted.reference.tenant() != self.binding.agent_resource().tenant()
            || accepted.initial_task.id != accepted.reference.execution_id().to_string()
            || accepted.initial_task.namespace != accepted.reference.namespace()
            || accepted.initial_task.tenant != accepted.reference.tenant()
            || accepted.initial_task.status.state != TaskState::Submitted
            || accepted.initial_task.context_id
                != accepted
                    .initial_task
                    .history
                    .first()
                    .and_then(|m| m.context_id.clone())
            || accepted
                .initial_task
                .metadata
                .get(GOVERNED_TASK_METADATA_KEY)
                != Some(
                    &serde_json::json!({"execution_id": accepted.reference.execution_id(), "binding_digest": self.binding.digest()}),
                )
            || accepted.initial_task.chain_id.is_some()
            || !accepted.initial_task.artifacts.is_empty()
            || accepted.initial_task.history.len() != 1
            || accepted.initial_task.history[0].task_id.as_deref()
                != Some(accepted.initial_task.id.as_str())
            || governed_provider_input_digest(&accepted.action)?
                != accepted.reference.request_digest()
            || accepted.action.provider.as_str() != self.bound.provider_name()
            || accepted.action.action_type != self.bound.action_type()
        {
            return Err(AgentRuntimeError::Conflict);
        }
        accepted
            .initial_task
            .validate()
            .map_err(|_| AgentRuntimeError::Invalid)?;
        let mut message = accepted.initial_task.history[0].clone();
        message.task_id = None;
        if let Some(invocation) = &accepted.federation_invocation {
            let signed = invocation.invocation()?;
            if serde_json::to_value(&signed.message)? != serde_json::to_value(&message)?
                || !accepted.permits.is_empty()
                || federated_execution_reference(
                    invocation,
                    accepted.reference.namespace(),
                    accepted.reference.tenant(),
                    self.binding.target().clone(),
                    &governed_provider_input_digest(&accepted.action)?,
                )? != accepted.reference
            {
                return Err(AgentRuntimeError::Conflict);
            }
        } else {
            permit_revision_tag(&accepted.permits)?;
        }
        if governed_provider_input_digest(&self.prepare_message(&message)?)?
            != accepted.reference.request_digest()
        {
            return Err(AgentRuntimeError::Conflict);
        }
        Ok(accepted)
    }

    async fn verify(&self, accepted: &Acceptance) -> Result<(), AgentRuntimeError> {
        if accepted.federation_invocation.is_some() {
            return Ok(());
        }
        let context = self
            .dependencies
            .contexts
            .recover_reference_for_observation(&accepted.reference)
            .await?;
        if permit_revision_tag(&accepted.permits)? != context.accepted_ceiling_revision() {
            return Err(AgentRuntimeError::Conflict);
        }
        self.dependencies
            .coordinator
            .verify_service_runtime_binding(
                &context,
                self.binding.digest(),
                self.binding
                    .service_plan()
                    .ok_or(AgentRuntimeError::Invalid)?
                    .direct_effects(),
            )
            .await?;
        Ok(())
    }
}
