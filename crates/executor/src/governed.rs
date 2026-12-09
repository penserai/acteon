//! Durable, directly mediated provider execution under exact root permits.
//! This does not install gateway/server-wide policy or govern provider internals.

pub mod abort;
pub mod history;
pub mod reconciliation;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use acteon_core::{
    Action, ActionError, ActionOutcome, ExecutionContextReference, PrincipalIdentity, ResourceKind,
    ResourceRef, TaskMessage,
};
use acteon_crypto::PayloadEncryptor;
use acteon_governance::context::{AcceptedEffect, TrustedContextStore};
use acteon_governance::permit::{
    PermitReference, PermittedAttempt, permit_revision_tag, permitted_attempt_digest,
};
use acteon_governance::{
    AttemptEvidenceReference, AttemptStatus, AuthorityCoordinator, CoordinationError,
    CoordinatorSnapshot, StartRegistration,
    federation::{FederatedAttempt, FederationImportRecord, SignedFederationInvocation},
};
use acteon_provider::{DynProvider, ProviderError};
use acteon_state::{KeyKind, StateKey, StateStore};
use acteon_time::Clock;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    ActionExecutor, AttemptGateError, AttemptSettlement, ExecutorConfig, ProviderAttempt,
    ProviderAttemptGate, ProviderAttemptOutcome, RegisteredProviderAttempt, RetryStrategy,
};

pub const OPERATION_KIND: &str = "governed_provider_operation";
pub const RESULT_KIND: &str = "governed_provider_result";
const MAX_BYTES: usize = 2 * 1024 * 1024;
const MAX_ATTEMPTS: u32 = 32;

#[derive(Debug, thiserror::Error)]
pub enum GovernedProviderError {
    #[error("invalid or unsupported governed provider definition")]
    Invalid,
    #[error("governed operation ownership or binding mismatch")]
    Ownership,
    #[error("governed operation conflicts with its durable definition")]
    Conflict,
    #[error("governed execution storage or verification unavailable")]
    Unavailable,
    #[error("governed attempt admission refused: {0}")]
    Admission(&'static str),
}

/// Qualified provider-specific evidence that an error had no external effect.
/// Generic connection/timeouts are ambiguous. Hosts must review this contract;
/// prompts, registry cards and client fields cannot establish it.
pub trait ProviderFailureContract: Send + Sync {
    fn revision(&self) -> &str;
    fn known_rejected(&self, error: &ProviderError) -> bool;
}
struct ConservativeFailures;
impl ProviderFailureContract for ConservativeFailures {
    fn revision(&self) -> &'static str {
        "uncertain-v1"
    }
    fn known_rejected(&self, _: &ProviderError) -> bool {
        false
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    provider: String,
    effect: AcceptedEffect,
    revision: String,
    failure_revision: String,
}

/// Privileged host binding. Endpoint identity/version must describe the actual
/// immutable provider instance and all additional protected resources. A provider
/// with dynamic destinations/internal retries needs a qualified resolver first.
#[derive(Clone)]
pub struct BoundProvider {
    provider: Arc<dyn DynProvider>,
    binding: Binding,
    failures: Arc<dyn ProviderFailureContract>,
    action_type: String,
    endpoint: ResourceRef,
    catalog_version: Option<ResourceRef>,
}
impl BoundProvider {
    pub fn new_trusted(
        provider: Arc<dyn DynProvider>,
        endpoint: &ResourceRef,
        action_type: &str,
        revision: &str,
        additional: Vec<ResourceRef>,
    ) -> Result<Self, GovernedProviderError> {
        if endpoint.kind() != ResourceKind::Endpoint
            || !valid_text(revision)
            || !valid_text(action_type)
        {
            return Err(GovernedProviderError::Invalid);
        }
        let mut resources = vec![
            ResourceRef::new(
                ResourceKind::Provider,
                endpoint.namespace(),
                endpoint.tenant(),
                provider.name(),
            )
            .map_err(|_| GovernedProviderError::Invalid)?,
            endpoint.clone(),
            ResourceRef::new(
                ResourceKind::Action,
                endpoint.namespace(),
                endpoint.tenant(),
                action_type,
            )
            .map_err(|_| GovernedProviderError::Invalid)?,
        ];
        resources.extend(additional);
        resources.sort();
        if resources.len() > 16
            || resources.windows(2).any(|r| r[0] == r[1])
            || resources
                .iter()
                .any(|r| r.namespace() != endpoint.namespace() || r.tenant() != endpoint.tenant())
        {
            return Err(GovernedProviderError::Invalid);
        }
        Ok(Self {
            binding: Binding {
                provider: provider.name().into(),
                effect: AcceptedEffect {
                    operation: "provider.execute".into(),
                    resources,
                },
                revision: revision.into(),
                failure_revision: "uncertain-v1".into(),
            },
            provider,
            failures: Arc::new(ConservativeFailures),
            action_type: action_type.into(),
            endpoint: endpoint.clone(),
            catalog_version: None,
        })
    }
    pub fn with_failure_contract(
        mut self,
        contract: Arc<dyn ProviderFailureContract>,
    ) -> Result<Self, GovernedProviderError> {
        if !valid_text(contract.revision()) {
            return Err(GovernedProviderError::Invalid);
        }
        self.binding.failure_revision = contract.revision().into();
        self.failures = contract;
        if self.catalog_version.is_some() {
            self.refresh_catalog_version()?;
        }
        Ok(self)
    }
    #[must_use]
    pub fn provider_name(&self) -> &str {
        &self.binding.provider
    }
    #[must_use]
    pub fn action_type(&self) -> &str {
        &self.action_type
    }
    #[must_use]
    pub fn catalog_version(&self) -> Option<&ResourceRef> {
        self.catalog_version.as_ref()
    }
    #[must_use]
    pub fn effect(&self) -> &AcceptedEffect {
        &self.binding.effect
    }

    pub(crate) fn catalog_definition(&self) -> crate::catalog::QualifiedProviderDefinition {
        crate::catalog::QualifiedProviderDefinition {
            namespace: self.endpoint.namespace().into(),
            tenant: self.endpoint.tenant().into(),
            provider: self.binding.provider.clone(),
            action_type: self.action_type.clone(),
            endpoint: self.endpoint.clone(),
            revision: self.binding.revision.clone(),
            failure_revision: self.binding.failure_revision.clone(),
            effect: self.binding.effect.clone(),
        }
    }

    pub(crate) fn is_provider(&self, provider: &Arc<dyn DynProvider>) -> bool {
        Arc::ptr_eq(&self.provider, provider)
    }

    /// Protect the complete trusted binding definition with a version route.
    /// Qualification is idempotent. The host remains responsible for reviewing
    /// the provider's immutable settings and failure contract before calling.
    pub fn qualify_for_catalog(mut self) -> Result<Self, GovernedProviderError> {
        if self.catalog_version.is_none() {
            self.refresh_catalog_version()?;
        }
        Ok(self)
    }

    fn refresh_catalog_version(&mut self) -> Result<(), GovernedProviderError> {
        if let Some(previous) = self.catalog_version.take() {
            self.binding.effect.resources.retain(|r| r != &previous);
        }
        if self.binding.effect.resources.len() >= 16 {
            return Err(GovernedProviderError::Invalid);
        }
        let bytes = serde_json::to_vec(&serde_json::json!({
            "format": "acteon.qualified_provider.v1", "binding": self.binding,
            "primary_action": self.action_type, "endpoint": self.endpoint,
        }))
        .map_err(|_| GovernedProviderError::Invalid)?;
        let version = ResourceRef::new(
            ResourceKind::Route,
            self.endpoint.namespace(),
            self.endpoint.tenant(),
            format!("provider-version/{:x}", Sha256::digest(bytes)),
        )
        .map_err(|_| GovernedProviderError::Invalid)?;
        self.binding.effect.resources.push(version.clone());
        self.binding.effect.resources.sort();
        self.catalog_version = Some(version);
        Ok(())
    }
}
fn valid_text(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 255
        && value.trim() == value
        && value != "*"
        && !value.chars().any(char::is_control)
}
fn canonical(value: serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let ordered: BTreeMap<_, _> = map.into_iter().map(|(k, v)| (k, canonical(v))).collect();
            serde_json::Value::Object(ordered.into_iter().collect())
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.into_iter().map(canonical).collect())
        }
        other => other,
    }
}
/// Semantic work binding. Delivery IDs, timestamps, tracing and signatures may
/// rotate; the first durable Action is retained and supplied to the provider.
pub fn governed_provider_input_digest(action: &Action) -> Result<String, GovernedProviderError> {
    let mut value = serde_json::to_value(action).map_err(|_| GovernedProviderError::Invalid)?;
    for field in [
        "id",
        "created_at",
        "trace_context",
        "signature",
        "kid",
        "signer_id",
    ] {
        value
            .as_object_mut()
            .ok_or(GovernedProviderError::Invalid)?
            .remove(field);
    }
    let raw = serde_json::to_vec(&canonical(value)).map_err(|_| GovernedProviderError::Invalid)?;
    Ok(format!("{:x}", Sha256::digest(raw)))
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    max_attempts: u32,
    delays_ns: Vec<u64>,
    timeout_ns: u64,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Operation {
    schema: u32,
    context: ExecutionContextReference,
    permits: Vec<PermitReference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    federation_invocation: Option<SignedFederationInvocation>,
    action: Action,
    binding: Binding,
    settings: Settings,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Evidence {
    schema: u32,
    context: ExecutionContextReference,
    binding: Binding,
    ordinal: u32,
    token: String,
    outcome: ActionOutcome,
    known: bool,
    retry_at_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum GovernedProviderStatus {
    Prepared,
    InFlight { attempt_id: String },
    AwaitingRetry { not_before_ms: i64 },
    Completed { outcome: ActionOutcome },
    ReconciliationRequired { attempt_id: String },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GovernedProviderReceipt {
    pub execution_id: Uuid,
    pub attempts: u32,
    pub status: GovernedProviderStatus,
}

struct Runtime {
    state: Arc<dyn StateStore>,
    coordinator: AuthorityCoordinator,
    contexts: Arc<TrustedContextStore>,
    bound: BoundProvider,
    settings: Settings,
    clock: Arc<dyn Clock>,
    encryptor: Option<Arc<PayloadEncryptor>>,
    reconciler: Option<Arc<dyn reconciliation::ProviderReconciliationVerifier>>,
    aborter: Option<Arc<dyn abort::ProviderAbortAdapter>>,
}
struct ObservationAuthority {
    resources: Vec<ResourceRef>,
    request_digest: String,
    root_id: String,
}
/// Direct provider boundary, not the rules/approval/chain dispatch pipeline.
/// Authentication and qualification are host prerequisites; no public server
/// enforce switch is enabled by constructing this object.
pub struct GovernedProviderExecutor {
    require_credential_authority: bool,
    runtime: Arc<Runtime>,
    executor: ActionExecutor,
}

fn operation_key(reference: &ExecutionContextReference) -> StateKey {
    StateKey::new(
        reference.namespace(),
        reference.tenant(),
        KeyKind::Custom(OPERATION_KIND.into()),
        reference.execution_id().to_string(),
    )
}
fn attempt_id(root: Uuid, ordinal: u32) -> String {
    Uuid::new_v5(&root, &ordinal.to_be_bytes()).to_string()
}
fn operation_attempt_id(op: &Operation, ordinal: u32) -> Result<String, GovernedProviderError> {
    match &op.federation_invocation {
        Some(invocation) => invocation
            .attempt_id(ordinal)
            .map_err(|_| GovernedProviderError::Conflict),
        None => Ok(attempt_id(op.context.execution_id(), ordinal)),
    }
}
fn result_key(op: &Operation, ordinal: u32) -> Result<StateKey, GovernedProviderError> {
    let id = operation_attempt_id(op, ordinal)?;
    Ok(StateKey::new(
        op.context.namespace(),
        op.context.tenant(),
        KeyKind::Custom(RESULT_KIND.into()),
        id,
    ))
}

fn federation_execution_id(
    invocation: &SignedFederationInvocation,
) -> Result<Uuid, GovernedProviderError> {
    let digest = invocation
        .digest()
        .map_err(|_| GovernedProviderError::Invalid)?;
    Ok(Uuid::new_v5(
        &Uuid::NAMESPACE_OID,
        format!("acteon.federated-execution.v1\0{digest}").as_bytes(),
    ))
}

fn federation_context_id(
    invocation: &SignedFederationInvocation,
) -> Result<Uuid, GovernedProviderError> {
    let digest = invocation
        .digest()
        .map_err(|_| GovernedProviderError::Invalid)?;
    Ok(Uuid::new_v5(
        &Uuid::NAMESPACE_OID,
        format!("acteon.federated-context.v1\0{digest}").as_bytes(),
    ))
}

/// Deterministic correlation reference for a signed foreign invocation. This
/// value carries no authority; the coordinator verifies the signature, import
/// and current restrictions before each provider start.
pub fn federated_execution_reference(
    invocation: &SignedFederationInvocation,
    namespace: &str,
    tenant: &str,
    target: PrincipalIdentity,
    provider_input_digest: &str,
) -> Result<ExecutionContextReference, GovernedProviderError> {
    invocation
        .invocation()
        .map_err(|_| GovernedProviderError::Invalid)?;
    ExecutionContextReference::new(
        federation_context_id(invocation)?,
        federation_execution_id(invocation)?,
        namespace.into(),
        tenant.into(),
        target,
        provider_input_digest.into(),
    )
    .map_err(|_| GovernedProviderError::Invalid)
}

fn federated_agent_message(action: &Action) -> Result<TaskMessage, GovernedProviderError> {
    let payload = action
        .payload
        .as_object()
        .filter(|payload| payload.len() == 1)
        .and_then(|payload| payload.get("a2a_message"))
        .ok_or(GovernedProviderError::Ownership)?;
    let message: TaskMessage =
        serde_json::from_value(payload.clone()).map_err(|_| GovernedProviderError::Ownership)?;
    if message.task_id.is_some() || message.validate().is_err() {
        return Err(GovernedProviderError::Ownership);
    }
    Ok(message)
}

fn invocation_matches_action(
    invocation: &acteon_governance::federation::FederationInvocation,
    action: &Action,
) -> Result<bool, GovernedProviderError> {
    let message = federated_agent_message(action)?;
    Ok(
        serde_json::to_value(&invocation.message).map_err(|_| GovernedProviderError::Invalid)?
            == serde_json::to_value(message).map_err(|_| GovernedProviderError::Invalid)?,
    )
}

fn federation_import<'a>(
    op: &Operation,
    snapshot: &'a CoordinatorSnapshot,
) -> Result<Option<&'a FederationImportRecord>, GovernedProviderError> {
    let Some(signed) = &op.federation_invocation else {
        return Ok(None);
    };
    let invocation = signed
        .invocation()
        .map_err(|_| GovernedProviderError::Conflict)?;
    let imported = snapshot
        .federation_imports
        .get(&invocation.import.id)
        .filter(|record| record.envelope_digest == invocation.import.envelope_digest)
        .ok_or(GovernedProviderError::Conflict)?;
    if op.permits.is_empty()
        && invocation_matches_action(&invocation, &op.action)?
        && governed_provider_input_digest(&op.action)? == op.context.request_digest()
        && imported.target == *op.context.principal()
        && imported.authority.incarnation == snapshot.incarnation
        && federation_execution_id(signed)? == op.context.execution_id()
        && imported.allows_effect(&op.binding.effect)
    {
        Ok(Some(imported))
    } else {
        Err(GovernedProviderError::Conflict)
    }
}

fn validate_evidence(
    e: &Evidence,
    op: &Operation,
    ordinal: u32,
    token: &str,
) -> Result<(), GovernedProviderError> {
    if e.schema != 1
        || e.context != op.context
        || e.binding != op.binding
        || e.ordinal != ordinal
        || e.token != token
        || !matches!(
            e.outcome,
            ActionOutcome::Executed(_) | ActionOutcome::Failed(_)
        )
        || (!e.known && !matches!(e.outcome, ActionOutcome::Failed(_)))
        || (e.retry_at_ms.is_some() && (!e.known || !matches!(e.outcome, ActionOutcome::Failed(_))))
        || e.retry_at_ms.is_some_and(|at| at < 0)
    {
        return Err(GovernedProviderError::Conflict);
    }
    Ok(())
}

/// Decode retained records identically for execution and read-only history.
fn decode_record<T: serde::de::DeserializeOwned>(
    encoded: &str,
    encryptor: Option<&PayloadEncryptor>,
) -> Result<(T, String), GovernedProviderError> {
    if encoded.len() > MAX_BYTES * 2 {
        return Err(GovernedProviderError::Invalid);
    }
    let raw = match encryptor {
        Some(e) => e
            .decrypt_str(encoded)
            .map_err(|_| GovernedProviderError::Unavailable)?,
        None => encoded.into(),
    };
    if raw.len() > MAX_BYTES {
        return Err(GovernedProviderError::Invalid);
    }
    let digest = format!("{:x}", Sha256::digest(raw.as_bytes()));
    Ok((
        serde_json::from_str(&raw).map_err(|_| GovernedProviderError::Invalid)?,
        digest,
    ))
}

impl Runtime {
    fn encode<T: Serialize>(&self, value: &T) -> Result<String, GovernedProviderError> {
        let raw = serde_json::to_string(value).map_err(|_| GovernedProviderError::Invalid)?;
        if raw.len() > MAX_BYTES {
            return Err(GovernedProviderError::Invalid);
        }
        match &self.encryptor {
            Some(e) => e
                .encrypt_str(&raw)
                .map_err(|_| GovernedProviderError::Unavailable),
            None => Ok(raw),
        }
    }
    fn decode<T: serde::de::DeserializeOwned>(
        &self,
        encoded: &str,
    ) -> Result<(T, String), GovernedProviderError> {
        decode_record(encoded, self.encryptor.as_deref())
    }
    async fn load_operation(
        &self,
        reference: &ExecutionContextReference,
        actor: &PrincipalIdentity,
    ) -> Result<Option<Operation>, GovernedProviderError> {
        if reference.principal() != actor {
            return Err(GovernedProviderError::Ownership);
        }
        let Some(raw) = self
            .state
            .get(&operation_key(reference))
            .await
            .map_err(|_| GovernedProviderError::Unavailable)?
        else {
            return Ok(None);
        };
        let (op, digest): (Operation, _) = self.decode(&raw)?;
        if op.schema != 1
            || op.context != *reference
            || op.binding != self.bound.binding
            || op.settings != self.settings
            || op.action.namespace.as_str() != reference.namespace()
            || op.action.tenant.as_str() != reference.tenant()
            || governed_provider_input_digest(&op.action)? != reference.request_digest()
        {
            return Err(GovernedProviderError::Conflict);
        }
        // Delivery identity and retry policy are excluded from the semantic input
        // digest. New starts additionally pin the original whole envelope.
        // Legacy starts keep their existing evidence level; never add a seal on read.
        let snapshot = self
            .coordinator
            .snapshot()
            .await
            .map_err(|_| GovernedProviderError::Unavailable)?;
        if federation_import(&op, &snapshot)?.is_none() {
            let verified = self
                .contexts
                .recover_reference_for_observation(&op.context)
                .await
                .map_err(|_| GovernedProviderError::Unavailable)?;
            if permit_revision_tag(&op.permits).map_err(|_| GovernedProviderError::Invalid)?
                != verified.accepted_ceiling_revision()
            {
                return Err(GovernedProviderError::Conflict);
            }
        }
        for ordinal in 0..MAX_ATTEMPTS {
            if let Some(seal) = snapshot
                .starts
                .get(&operation_attempt_id(&op, ordinal)?)
                .and_then(|start| start.operation_evidence.as_ref())
                && (seal.id != reference.execution_id().to_string() || seal.digest != digest)
            {
                return Err(GovernedProviderError::Conflict);
            }
        }
        Ok(Some(op))
    }
    async fn operation_evidence(
        &self,
        op: &Operation,
    ) -> Result<AttemptEvidenceReference, GovernedProviderError> {
        let key = operation_key(&op.context);
        let raw = self
            .state
            .get(&key)
            .await
            .map_err(|_| GovernedProviderError::Unavailable)?
            .ok_or(GovernedProviderError::Unavailable)?;
        let (stored, digest): (Operation, _) = self.decode(&raw)?;
        if serde_json::to_value(&stored).map_err(|_| GovernedProviderError::Invalid)?
            != serde_json::to_value(op).map_err(|_| GovernedProviderError::Invalid)?
        {
            return Err(GovernedProviderError::Conflict);
        }
        Ok(AttemptEvidenceReference {
            id: key.id.clone(),
            digest,
        })
    }
    async fn load_evidence(
        &self,
        op: &Operation,
        ordinal: u32,
        token: &str,
    ) -> Result<Option<(Evidence, AttemptEvidenceReference)>, GovernedProviderError> {
        let key = result_key(op, ordinal)?;
        let Some(raw) = self
            .state
            .get(&key)
            .await
            .map_err(|_| GovernedProviderError::Unavailable)?
        else {
            return Ok(None);
        };
        let (e, digest): (Evidence, _) = self.decode(&raw)?;
        validate_evidence(&e, op, ordinal, token)?;
        Ok(Some((
            e,
            AttemptEvidenceReference {
                id: key.id.clone(),
                digest,
            },
        )))
    }
    async fn observation_authority(
        &self,
        op: &Operation,
        snapshot: &CoordinatorSnapshot,
    ) -> Result<ObservationAuthority, GovernedProviderError> {
        if let Some(imported) = federation_import(op, snapshot)? {
            return Ok(ObservationAuthority {
                resources: op.binding.effect.resources.clone(),
                request_digest: op.context.request_digest().to_owned(),
                root_id: imported.root_id.clone(),
            });
        }
        let verified = self
            .contexts
            .recover_reference_for_observation(&op.context)
            .await
            .map_err(|_| GovernedProviderError::Unavailable)?;
        if verified.authority_stamp().incarnation != snapshot.incarnation {
            return Err(GovernedProviderError::Conflict);
        }
        Ok(ObservationAuthority {
            resources: verified
                .effect_registration_resources(&op.binding.effect)
                .map_err(|_| GovernedProviderError::Conflict)?,
            request_digest: permitted_attempt_digest(
                &op.context,
                &op.binding.effect,
                1,
                &op.permits,
            )
            .map_err(|_| GovernedProviderError::Conflict)?,
            root_id: op.context.execution_id().to_string(),
        })
    }
    async fn observe(
        &self,
        op: &Operation,
    ) -> Result<GovernedProviderReceipt, GovernedProviderError> {
        let snapshot = self
            .coordinator
            .snapshot()
            .await
            .map_err(|_| GovernedProviderError::Unavailable)?;
        let authority = self.observation_authority(op, &snapshot).await?;
        let mut receipt = GovernedProviderReceipt {
            execution_id: op.context.execution_id(),
            attempts: 0,
            status: GovernedProviderStatus::Prepared,
        };
        for ordinal in 0..op.settings.max_attempts {
            let id = operation_attempt_id(op, ordinal)?;
            let Some(start) = snapshot.starts.get(&id) else {
                return Ok(receipt);
            };
            if start.request_digest != authority.request_digest
                || start.subject != op.context.principal().id()
                || start.resources.iter().ne(authority.resources.iter())
                || start
                    .reservation
                    .as_ref()
                    .is_none_or(|r| r.root_id != authority.root_id || r.units != 1)
            {
                return Err(GovernedProviderError::Conflict);
            }
            receipt.attempts = ordinal + 1;
            if start.reconciliation.is_some() {
                let outcome = self
                    .observe_resolution(op, ordinal, start, None)
                    .await?
                    .ok_or(GovernedProviderError::Unavailable)?;
                receipt.status = GovernedProviderStatus::Completed { outcome };
                return Ok(receipt);
            }
            let original = self.load_evidence(op, ordinal, &start.token).await?;
            // Already-known ordinary evidence takes precedence over an
            // uncommitted finality candidate, including settlement ack loss.
            if original.as_ref().is_none_or(|(e, _)| !e.known)
                && let Some(outcome) = self
                    .observe_resolution(
                        op,
                        ordinal,
                        start,
                        original.as_ref().map(|(_, reference)| reference),
                    )
                    .await?
            {
                receipt.status = GovernedProviderStatus::Completed { outcome };
                return Ok(receipt);
            }
            let Some((e, reference)) = original else {
                receipt.status = if start.status == AttemptStatus::InFlight {
                    GovernedProviderStatus::InFlight { attempt_id: id }
                } else {
                    GovernedProviderStatus::ReconciliationRequired { attempt_id: id }
                };
                return Ok(receipt);
            };
            if start
                .evidence
                .as_ref()
                .is_some_and(|prior| prior != &reference)
            {
                return Err(GovernedProviderError::Conflict);
            }
            let status = if e.known {
                AttemptStatus::Settled
            } else {
                AttemptStatus::Uncertain
            };
            self.coordinator
                .settle_with_evidence(&id, &start.token, status, reference)
                .await
                .map_err(|_| GovernedProviderError::Unavailable)?;
            if !e.known {
                receipt.status = GovernedProviderStatus::ReconciliationRequired { attempt_id: id };
                return Ok(receipt);
            }
            if let Some(not_before_ms) = e.retry_at_ms {
                receipt.status = GovernedProviderStatus::AwaitingRetry { not_before_ms };
            } else {
                receipt.status = GovernedProviderStatus::Completed { outcome: e.outcome };
                return Ok(receipt);
            }
        }
        Ok(receipt)
    }
}

impl GovernedProviderExecutor {
    pub(crate) fn bound_provider(&self) -> &BoundProvider {
        &self.runtime.bound
    }
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        state: Arc<dyn StateStore>,
        coordinator: AuthorityCoordinator,
        contexts: Arc<TrustedContextStore>,
        bound: BoundProvider,
        config: ExecutorConfig,
        clock: Arc<dyn Clock>,
        encryptor: Option<Arc<PayloadEncryptor>>,
    ) -> Result<Self, GovernedProviderError> {
        if config.max_retries >= MAX_ATTEMPTS
            || config.max_concurrent == 0
            || config.execution_timeout.is_zero()
        {
            return Err(GovernedProviderError::Invalid);
        }
        let settings = Settings {
            max_attempts: config.max_retries + 1,
            delays_ns: (0..config.max_retries)
                .map(|n| {
                    u64::try_from(config.retry_strategy.delay_for(n).as_nanos())
                        .map_err(|_| GovernedProviderError::Invalid)
                })
                .collect::<Result<_, _>>()?,
            timeout_ns: u64::try_from(config.execution_timeout.as_nanos())
                .map_err(|_| GovernedProviderError::Invalid)?,
        };
        let mut execution = config;
        execution.retry_strategy = RetryStrategy::Constant {
            delay: Duration::ZERO,
        };
        Ok(Self {
            require_credential_authority: false,
            runtime: Arc::new(Runtime {
                state,
                coordinator,
                contexts,
                bound,
                settings,
                clock: clock.clone(),
                encryptor,
                reconciler: None,
                aborter: None,
            }),
            executor: ActionExecutor::new(execution)
                .clock(clock)
                .require_attempt_gate(),
        })
    }
    /// Refuse execution under actor-only compatibility contexts. Hosts exposing
    /// credential-governed work must use credentialed capture and this profile.
    #[must_use]
    pub fn require_credential_authority(mut self) -> Self {
        self.require_credential_authority = true;
        self
    }
    /// Replay/repair known evidence without execution, including after expiry.
    pub async fn inspect(
        &self,
        reference: &ExecutionContextReference,
        actor: &PrincipalIdentity,
    ) -> Result<Option<GovernedProviderReceipt>, GovernedProviderError> {
        let Some(op) = self.runtime.load_operation(reference, actor).await? else {
            return Ok(None);
        };
        Ok(Some(self.runtime.observe(&op).await?))
    }
    /// Caller identity is independently authenticated by the host. Root context
    /// and endpoint binding cannot be derived from untrusted SDK metadata.
    pub async fn execute(
        &self,
        reference: &ExecutionContextReference,
        permits: &[PermitReference],
        action: &Action,
        actor: &PrincipalIdentity,
    ) -> Result<GovernedProviderReceipt, GovernedProviderError> {
        if actor != reference.principal()
            || action.namespace.as_str() != reference.namespace()
            || action.tenant.as_str() != reference.tenant()
            || governed_provider_input_digest(action)? != reference.request_digest()
        {
            return Err(GovernedProviderError::Ownership);
        }
        if action.template.is_some() || !action.attachments.is_empty() {
            return Err(GovernedProviderError::Invalid);
        }
        let effect = &self.runtime.bound.binding.effect;
        if action.action_type != self.runtime.bound.action_type
            || effect
                .resources
                .iter()
                .any(|r| r.namespace() != reference.namespace() || r.tenant() != reference.tenant())
        {
            return Err(GovernedProviderError::Invalid);
        }
        let verified = self
            .runtime
            .contexts
            .recover_reference_for_observation(reference)
            .await
            .map_err(|_| GovernedProviderError::Unavailable)?;
        if self.require_credential_authority && verified.credential_authority().is_none() {
            return Err(GovernedProviderError::Admission(
                "CREDENTIAL_AUTHORITY_REQUIRED",
            ));
        }
        if permit_revision_tag(permits).map_err(|_| GovernedProviderError::Invalid)?
            != verified.accepted_ceiling_revision()
        {
            return Err(GovernedProviderError::Ownership);
        }
        let mut selected = permits.to_vec();
        selected.sort_by(|a, b| a.id.cmp(&b.id));
        let proposed = Operation {
            schema: 1,
            context: reference.clone(),
            permits: selected,
            federation_invocation: None,
            action: action.clone(),
            binding: self.runtime.bound.binding.clone(),
            settings: self.runtime.settings.clone(),
        };
        self.runtime
            .state
            .check_and_set(
                &operation_key(reference),
                &self.runtime.encode(&proposed)?,
                None,
            )
            .await
            .map_err(|_| GovernedProviderError::Unavailable)?;
        let op = self
            .runtime
            .load_operation(reference, actor)
            .await?
            .ok_or(GovernedProviderError::Unavailable)?;
        if op.permits != proposed.permits {
            return Err(GovernedProviderError::Conflict);
        }
        let before = self.runtime.observe(&op).await?;
        let base = match before.status {
            GovernedProviderStatus::Prepared => 0,
            GovernedProviderStatus::AwaitingRetry { .. } => before.attempts,
            _ => return Ok(before),
        };
        let refused = Arc::new(Mutex::new(None));
        let gate = Gate {
            runtime: self.runtime.clone(),
            op: op.clone(),
            base,
            refused: refused.clone(),
        };
        let _outcome = self
            .executor
            .execute_with_gate(
                &op.action,
                self.runtime.bound.provider.as_ref(),
                None,
                &gate,
            )
            .await;
        let result = self.runtime.observe(&op).await?;
        if matches!(
            result.status,
            GovernedProviderStatus::Prepared | GovernedProviderStatus::AwaitingRetry { .. }
        ) && let Some(error) = *refused
            .lock()
            .map_err(|_| GovernedProviderError::Unavailable)?
        {
            return Err(refused_gate_error(error));
        }
        Ok(result)
    }

    /// Execute an exact provider input authorized by a signed foreign intent
    /// and an already admitted local federation import. Each provider attempt
    /// rechecks current trust, expiry, effect attenuation and root budget in the
    /// coordinator CAS immediately before delivery.
    pub async fn execute_federated(
        &self,
        signed: &SignedFederationInvocation,
        action: &Action,
        target: &PrincipalIdentity,
    ) -> Result<GovernedProviderReceipt, GovernedProviderError> {
        let invocation = signed
            .invocation()
            .map_err(|_| GovernedProviderError::Invalid)?;
        let input_digest = governed_provider_input_digest(action)?;
        if !invocation_matches_action(&invocation, action)? {
            return Err(GovernedProviderError::Ownership);
        }
        let snapshot = self
            .runtime
            .coordinator
            .snapshot()
            .await
            .map_err(|_| GovernedProviderError::Unavailable)?;
        let imported = snapshot
            .federation_imports
            .get(&invocation.import.id)
            .filter(|record| record.envelope_digest == invocation.import.envelope_digest)
            .ok_or(GovernedProviderError::Ownership)?;
        if imported.target != *target
            || action.namespace.as_str() != imported.agent_resource.namespace()
            || action.tenant.as_str() != imported.agent_resource.tenant()
            || action.action_type != self.runtime.bound.action_type
            || action.template.is_some()
            || !action.attachments.is_empty()
            || self
                .runtime
                .bound
                .binding
                .effect
                .resources
                .iter()
                .any(|resource| {
                    resource.namespace() != action.namespace.as_str()
                        || resource.tenant() != action.tenant.as_str()
                })
        {
            return Err(GovernedProviderError::Ownership);
        }
        let reference = federated_execution_reference(
            signed,
            action.namespace.as_str(),
            action.tenant.as_str(),
            target.clone(),
            &input_digest,
        )?;
        let proposed = Operation {
            schema: 1,
            context: reference.clone(),
            permits: Vec::new(),
            federation_invocation: Some(signed.clone()),
            action: action.clone(),
            binding: self.runtime.bound.binding.clone(),
            settings: self.runtime.settings.clone(),
        };
        if let Some(existing) = self.runtime.load_operation(&reference, target).await? {
            if existing.federation_invocation.as_ref() != Some(signed) {
                return Err(GovernedProviderError::Conflict);
            }
            let observed = self.runtime.observe(&existing).await?;
            if !matches!(
                observed.status,
                GovernedProviderStatus::Prepared | GovernedProviderStatus::AwaitingRetry { .. }
            ) {
                return Ok(observed);
            }
        }
        let prepared = self.prepare_federated(signed, action, target).await?;
        if prepared != reference {
            return Err(GovernedProviderError::Conflict);
        }
        self.runtime
            .state
            .check_and_set(
                &operation_key(&reference),
                &self.runtime.encode(&proposed)?,
                None,
            )
            .await
            .map_err(|_| GovernedProviderError::Unavailable)?;
        let op = self
            .runtime
            .load_operation(&reference, target)
            .await?
            .ok_or(GovernedProviderError::Unavailable)?;
        if op.federation_invocation.as_ref() != Some(signed) {
            return Err(GovernedProviderError::Conflict);
        }
        self.run(&op).await
    }

    /// Verify current signed federation authority and the exact provider input
    /// before a host persists higher-level task admission. No budget is spent
    /// and no provider is called; execution repeats the check in its start CAS.
    pub async fn prepare_federated(
        &self,
        signed: &SignedFederationInvocation,
        action: &Action,
        target: &PrincipalIdentity,
    ) -> Result<ExecutionContextReference, GovernedProviderError> {
        let request_digest = governed_provider_input_digest(action)?;
        let invocation = signed
            .invocation()
            .map_err(|_| GovernedProviderError::Invalid)?;
        if !invocation_matches_action(&invocation, action)?
            || action.action_type != self.runtime.bound.action_type
            || action.template.is_some()
            || !action.attachments.is_empty()
        {
            return Err(GovernedProviderError::Ownership);
        }
        let expected_authority = self
            .runtime
            .coordinator
            .snapshot()
            .await
            .map_err(|_| GovernedProviderError::Unavailable)?
            .stamp();
        let imported = self
            .runtime
            .coordinator
            .check_federated_attempt(FederatedAttempt {
                invocation: signed,
                effect: &self.runtime.bound.binding.effect,
                request_digest: &request_digest,
                ordinal: 0,
                units: 1,
                expected_authority: &expected_authority,
                clock: self.runtime.clock.as_ref(),
            })
            .await
            .map_err(|error| match error {
                CoordinationError::State(_) => GovernedProviderError::Unavailable,
                _ => GovernedProviderError::Admission("FEDERATION_AUTHORITY_DENIED"),
            })?;
        if imported.target != *target
            || action.namespace.as_str() != imported.agent_resource.namespace()
            || action.tenant.as_str() != imported.agent_resource.tenant()
            || self
                .runtime
                .bound
                .binding
                .effect
                .resources
                .iter()
                .any(|resource| {
                    resource.namespace() != action.namespace.as_str()
                        || resource.tenant() != action.tenant.as_str()
                })
        {
            return Err(GovernedProviderError::Ownership);
        }
        federated_execution_reference(
            signed,
            action.namespace.as_str(),
            action.tenant.as_str(),
            target.clone(),
            &request_digest,
        )
    }

    async fn run(&self, op: &Operation) -> Result<GovernedProviderReceipt, GovernedProviderError> {
        let before = self.runtime.observe(op).await?;
        let base = match before.status {
            GovernedProviderStatus::Prepared => 0,
            GovernedProviderStatus::AwaitingRetry { .. } => before.attempts,
            _ => return Ok(before),
        };
        let refused = Arc::new(Mutex::new(None));
        let gate = Gate {
            runtime: self.runtime.clone(),
            op: op.clone(),
            base,
            refused: refused.clone(),
        };
        let _outcome = self
            .executor
            .execute_with_gate(
                &op.action,
                self.runtime.bound.provider.as_ref(),
                None,
                &gate,
            )
            .await;
        let result = self.runtime.observe(op).await?;
        if matches!(
            result.status,
            GovernedProviderStatus::Prepared | GovernedProviderStatus::AwaitingRetry { .. }
        ) && let Some(error) = *refused
            .lock()
            .map_err(|_| GovernedProviderError::Unavailable)?
        {
            return Err(refused_gate_error(error));
        }
        Ok(result)
    }
}

struct Gate {
    runtime: Arc<Runtime>,
    op: Operation,
    base: u32,
    refused: Arc<Mutex<Option<AttemptGateError>>>,
}
struct Guard {
    runtime: Arc<Runtime>,
    op: Operation,
    ordinal: u32,
    id: String,
    token: String,
}
fn refused_gate_error(error: AttemptGateError) -> GovernedProviderError {
    match error {
        AttemptGateError::Unavailable => GovernedProviderError::Unavailable,
        _ => GovernedProviderError::Admission(error.code()),
    }
}

fn admission_error(error: &CoordinationError) -> AttemptGateError {
    match error {
        CoordinationError::State(_) | CoordinationError::Contention => {
            AttemptGateError::Unavailable
        }
        _ => AttemptGateError::Denied,
    }
}
#[async_trait]
impl ProviderAttemptGate for Gate {
    async fn start(
        &self,
        attempt: ProviderAttempt<'_>,
    ) -> Result<Box<dyn RegisteredProviderAttempt>, AttemptGateError> {
        let result = self.start_inner(attempt).await;
        if let Err(error) = &result {
            *self
                .refused
                .lock()
                .map_err(|_| AttemptGateError::Unavailable)? = Some(*error);
        }
        result
    }
}
impl Gate {
    async fn wait_for_retry(&self, ordinal: u32) -> Result<(), AttemptGateError> {
        if ordinal == 0 {
            return Ok(());
        }
        let snapshot = self
            .runtime
            .coordinator
            .snapshot()
            .await
            .map_err(|_| AttemptGateError::Unavailable)?;
        let prior = snapshot
            .starts
            .get(
                &operation_attempt_id(&self.op, ordinal - 1)
                    .map_err(|_| AttemptGateError::Conflict)?,
            )
            .ok_or(AttemptGateError::Conflict)?;
        let (evidence, reference) = self
            .runtime
            .load_evidence(&self.op, ordinal - 1, &prior.token)
            .await
            .map_err(|_| AttemptGateError::Unavailable)?
            .ok_or(AttemptGateError::Conflict)?;
        if prior.status != AttemptStatus::Settled
            || prior.evidence.as_ref() != Some(&reference)
            || !evidence.known
        {
            return Err(AttemptGateError::Conflict);
        }
        let due = evidence.retry_at_ms.ok_or(AttemptGateError::Conflict)?;
        let deadline = match &self.op.federation_invocation {
            Some(signed) => {
                signed
                    .invocation()
                    .map_err(|_| AttemptGateError::Conflict)?
                    .expires_at_ms
            }
            None => self
                .runtime
                .contexts
                .recover_reference_for_observation(&self.op.context)
                .await
                .map_err(|_| AttemptGateError::Unavailable)?
                .deadline_ms(),
        };
        let wake = due.min(deadline);
        let now = self.runtime.clock.now().timestamp_millis();
        if wake > now {
            self.runtime
                .clock
                .sleep(Duration::from_millis(
                    u64::try_from(wake - now).map_err(|_| AttemptGateError::Denied)?,
                ))
                .await;
        }
        Ok(())
    }

    async fn register(
        &self,
        ordinal: u32,
        id: &str,
        envelope: &AttemptEvidenceReference,
    ) -> Result<StartRegistration, AttemptGateError> {
        let result = if let Some(invocation) = &self.op.federation_invocation {
            let expected_authority = self
                .runtime
                .coordinator
                .snapshot()
                .await
                .map_err(|_| AttemptGateError::Unavailable)?
                .stamp();
            self.runtime
                .coordinator
                .register_federated_attempt_with_operation(
                    FederatedAttempt {
                        invocation,
                        effect: &self.op.binding.effect,
                        request_digest: self.op.context.request_digest(),
                        ordinal,
                        units: 1,
                        expected_authority: &expected_authority,
                        clock: self.runtime.clock.as_ref(),
                    },
                    envelope,
                )
                .await
        } else {
            let context = self
                .runtime
                .contexts
                .recover_reference(
                    &self.op.context,
                    self.runtime.clock.now().timestamp_millis(),
                )
                .await
                .map_err(|_| AttemptGateError::Denied)?;
            self.runtime
                .coordinator
                .register_permitted_attempt_with_operation(
                    PermittedAttempt {
                        id,
                        context: &context,
                        permits: &self.op.permits,
                        effect: &self.op.binding.effect,
                        request_digest: self.op.context.request_digest(),
                        units: 1,
                        clock: self.runtime.clock.as_ref(),
                    },
                    envelope,
                )
                .await
        };
        result.map_err(|error| admission_error(&error))
    }

    async fn start_inner(
        &self,
        attempt: ProviderAttempt<'_>,
    ) -> Result<Box<dyn RegisteredProviderAttempt>, AttemptGateError> {
        let ordinal = self
            .base
            .checked_add(attempt.ordinal)
            .filter(|n| *n < self.op.settings.max_attempts)
            .ok_or(AttemptGateError::Denied)?;
        if attempt.provider_name != self.op.binding.provider
            || governed_provider_input_digest(attempt.action)
                .map_err(|_| AttemptGateError::Conflict)?
                != self.op.context.request_digest()
        {
            return Err(AttemptGateError::Conflict);
        }
        self.wait_for_retry(ordinal).await?;
        let id = operation_attempt_id(&self.op, ordinal).map_err(|_| AttemptGateError::Conflict)?;
        let envelope = self
            .runtime
            .operation_evidence(&self.op)
            .await
            .map_err(|_| AttemptGateError::Conflict)?;
        let result = self.register(ordinal, &id, &envelope).await?;
        let StartRegistration::New(record) = result else {
            return Err(AttemptGateError::Conflict);
        };
        Ok(Box::new(Guard {
            runtime: self.runtime.clone(),
            op: self.op.clone(),
            ordinal,
            id,
            token: record.token,
        }))
    }
}
#[async_trait]
impl RegisteredProviderAttempt for Guard {
    async fn finish(
        self: Box<Self>,
        outcome: ProviderAttemptOutcome<'_>,
    ) -> Result<AttemptSettlement, AttemptGateError> {
        let (outcome, known, retryable) = match outcome {
            ProviderAttemptOutcome::Succeeded(response) => {
                (ActionOutcome::Executed(response.clone()), true, false)
            }
            ProviderAttemptOutcome::Failed(error) => (
                ActionOutcome::Failed(ActionError {
                    code: "PROVIDER_ERROR".into(),
                    message: error.public_message(),
                    retryable: false,
                    attempts: self.ordinal + 1,
                }),
                self.runtime.bound.failures.known_rejected(error),
                error.is_retryable(),
            ),
            ProviderAttemptOutcome::TimedOut => (
                ActionOutcome::Failed(ActionError {
                    code: "TIMEOUT".into(),
                    message: "provider execution timed out".into(),
                    retryable: false,
                    attempts: self.ordinal + 1,
                }),
                false,
                false,
            ),
        };
        let retry_at_ms = if known && retryable && self.ordinal + 1 < self.op.settings.max_attempts
        {
            let ns = self.op.settings.delays_ns[self.ordinal as usize];
            let ms = u64::try_from(u128::from(ns).div_ceil(1_000_000))
                .map_err(|_| AttemptGateError::Unavailable)?;
            Some(
                self.runtime
                    .clock
                    .now()
                    .timestamp_millis()
                    .checked_add(i64::try_from(ms).map_err(|_| AttemptGateError::Unavailable)?)
                    .ok_or(AttemptGateError::Unavailable)?,
            )
        } else {
            None
        };
        let evidence = Evidence {
            schema: 1,
            context: self.op.context.clone(),
            binding: self.op.binding.clone(),
            ordinal: self.ordinal,
            token: self.token.clone(),
            outcome,
            known,
            retry_at_ms,
        };
        let key = result_key(&self.op, self.ordinal).map_err(|_| AttemptGateError::Conflict)?;
        self.runtime
            .state
            .check_and_set(
                &key,
                &self
                    .runtime
                    .encode(&evidence)
                    .map_err(|_| AttemptGateError::Unavailable)?,
                None,
            )
            .await
            .map_err(|_| AttemptGateError::Unavailable)?;
        let (saved, reference) = self
            .runtime
            .load_evidence(&self.op, self.ordinal, &self.token)
            .await
            .map_err(|_| AttemptGateError::Unavailable)?
            .ok_or(AttemptGateError::Unavailable)?;
        let status = if saved.known {
            AttemptStatus::Settled
        } else {
            AttemptStatus::Uncertain
        };
        self.runtime
            .coordinator
            .settle_with_evidence(&self.id, &self.token, status, reference)
            .await
            .map_err(|_| AttemptGateError::Unavailable)?;
        Ok(if saved.known {
            AttemptSettlement::Settled
        } else {
            AttemptSettlement::Uncertain
        })
    }
}
