use acteon_core::{
    Action, ActionOutcome, ExecutionContextReference, PrincipalIdentity, PrincipalKind,
    ProviderResponse, ResourceKind, ResourceRef, TaskMessage, TaskRole,
};
use acteon_crypto::{PayloadEncryptor, parse_master_key};
use acteon_executor::governed::abort::{
    ProviderAbortAdapter, ProviderAbortDisposition, ProviderAbortStatus,
};
use acteon_executor::governed::history::{HistoricalProviderStore, OperationIntegrity};
use acteon_executor::governed::reconciliation::ReconciliationAttempt;
use acteon_executor::governed::{
    BoundProvider, GovernedProviderError, GovernedProviderExecutor, GovernedProviderStatus,
    OPERATION_KIND, ProviderFailureContract, RESULT_KIND, governed_provider_input_digest,
};
use acteon_executor::{ExecutorConfig, RetryStrategy};
use acteon_executor::{
    GovernedProviderMediator, ProviderExecutionAuthority, ProviderExecutionMediator,
    ProviderInvocation, ProviderInvocationOrigin,
};
use acteon_governance::context::{
    ContextBinding, ContextSigningKey, ExecutionContextHandle, RootContextAdmission,
    TrustedContextStore,
};
use acteon_governance::permit::{ExecutionPermit, PermitIssuanceCeiling, PermitReference};
use acteon_governance::{
    AuthorityChange, AuthorityCoordinator, COORDINATOR_KIND, CoordinatorLimits, RootBudgetLimits,
    federation::{
        EvaluatedFederationTrustPublication, FederatedDelegationImport, FederationEnvelope,
        FederationEnvelopeSigner, FederationGrantCeiling, FederationImportReference,
        FederationInvocation, FederationTrust, FederationTrustIssuanceCeiling,
        SignedFederationInvocation,
    },
};
use acteon_provider::{DynProvider, ProviderError};
use acteon_state::testing::faults::{FaultStore, FaultTiming, WriteOperation};
use acteon_state::{KeyKind, StateKey, StateStore};
use acteon_state_memory::MemoryStateStore;
use acteon_time::ManualClock;
use async_trait::async_trait;
use sha2::{Digest, Sha256};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;
use tokio::sync::{Notify, Semaphore};

#[derive(Clone, Copy)]
enum Mode {
    Success,
    Connection,
    Block,
    RejectFirst,
}
struct Counting {
    mode: Mode,
    calls: AtomicUsize,
    ids: Mutex<Vec<String>>,
    entered: Notify,
    release: Semaphore,
}
impl Counting {
    fn new(mode: Mode) -> Self {
        Self {
            mode,
            calls: AtomicUsize::new(0),
            ids: Mutex::new(Vec::new()),
            entered: Notify::new(),
            release: Semaphore::new(0),
        }
    }
}
#[async_trait]
impl DynProvider for Counting {
    fn name(&self) -> &'static str {
        "selected"
    }
    async fn execute(&self, action: &Action) -> Result<ProviderResponse, ProviderError> {
        let count = self.calls.fetch_add(1, Ordering::SeqCst);
        self.ids.lock().unwrap().push(action.id.to_string());
        self.entered.notify_one();
        match self.mode {
            Mode::Connection => {
                return Err(ProviderError::Connection("private upstream details".into()));
            }
            Mode::RejectFirst if count == 0 => return Err(ProviderError::RateLimited),
            Mode::Block => self.release.acquire().await.unwrap().forget(),
            _ => {}
        }
        Ok(ProviderResponse::success(
            serde_json::json!({"secret":"receipt-secret","input":action.payload}),
        ))
    }
    async fn health_check(&self) -> Result<(), ProviderError> {
        Ok(())
    }
}
struct KnownRateLimit;
impl ProviderFailureContract for KnownRateLimit {
    fn revision(&self) -> &'static str {
        "reviewed-rate-limit-v1"
    }
    fn known_rejected(&self, error: &ProviderError) -> bool {
        matches!(error, ProviderError::RateLimited)
    }
}

#[derive(Clone, Copy)]
enum AbortMode {
    Unsupported,
    Finality,
    Block,
}
struct AbortAdapter {
    mode: AbortMode,
    calls: AtomicUsize,
    entered: Notify,
    release: Semaphore,
}
impl AbortAdapter {
    fn new(mode: AbortMode) -> Self {
        Self {
            mode,
            calls: AtomicUsize::new(0),
            entered: Notify::new(),
            release: Semaphore::new(0),
        }
    }
}
#[async_trait]
impl ProviderAbortAdapter for AbortAdapter {
    fn revision(&self) -> &'static str {
        "abort-adapter-v1"
    }

    async fn abort(
        &self,
        attempt: &ReconciliationAttempt,
    ) -> Result<ProviderAbortDisposition, GovernedProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.entered.notify_one();
        match self.mode {
            AbortMode::Unsupported => Ok(ProviderAbortDisposition::Unsupported),
            AbortMode::Finality => Ok(ProviderAbortDisposition::FinalityProof(finality_proof(
                attempt.clone(),
                acteon_executor::governed::reconciliation::ProviderFinality::NoEffect {
                    reason: "provider confirmed the attempt cannot take effect".into(),
                },
            ))),
            AbortMode::Block => {
                self.release.acquire().await.unwrap().forget();
                Ok(ProviderAbortDisposition::Uncertain)
            }
        }
    }
}
fn actor() -> PrincipalIdentity {
    PrincipalIdentity::new("agent", PrincipalKind::Agent).unwrap()
}
fn references() -> Vec<PermitReference> {
    vec![PermitReference {
        id: "permit".into(),
        accepted_revision: 1,
    }]
}
fn endpoint() -> ResourceRef {
    ResourceRef::new(ResourceKind::Endpoint, "city", "tenant", "endpoint-v1").unwrap()
}
fn config() -> ExecutorConfig {
    ExecutorConfig {
        max_retries: 2,
        max_concurrent: 1,
        execution_timeout: Duration::from_secs(1),
        retry_strategy: RetryStrategy::Constant {
            delay: Duration::ZERO,
        },
    }
}
fn bound(provider: Arc<dyn DynProvider>, known: bool) -> BoundProvider {
    let selected = provider.clone();
    let binding =
        BoundProvider::new_trusted(provider, &endpoint(), "work", "definition-v1", vec![]).unwrap();
    let binding = if known {
        binding
            .with_failure_contract(Arc::new(KnownRateLimit))
            .unwrap()
    } else {
        binding
    };
    let catalog =
        acteon_executor::catalog::QualifiedProviderCatalog::new_trusted(vec![binding]).unwrap();
    let probe = Action::new("city", "tenant", "original", "work", serde_json::json!({}));
    catalog.resolve(&probe, &selected).unwrap().clone()
}
struct Fixture {
    state: Arc<dyn StateStore>,
    coordinator: AuthorityCoordinator,
    contexts: Arc<TrustedContextStore>,
    clock: Arc<ManualClock>,
    reference: ExecutionContextReference,
    action: Action,
    settings: ExecutorConfig,
    known: bool,
}
impl Fixture {
    fn history(&self, encryptor: Option<Arc<PayloadEncryptor>>) -> HistoricalProviderStore {
        HistoricalProviderStore::new(
            self.state.clone(),
            self.coordinator.clone(),
            self.contexts.clone(),
            encryptor,
        )
    }
    fn driver(
        &self,
        provider: Arc<dyn DynProvider>,
        encryptor: Option<Arc<PayloadEncryptor>>,
    ) -> GovernedProviderExecutor {
        GovernedProviderExecutor::new(
            self.state.clone(),
            self.coordinator.clone(),
            self.contexts.clone(),
            bound(provider, self.known),
            self.settings.clone(),
            self.clock.clone(),
            encryptor,
        )
        .unwrap()
    }
}
async fn fixture(
    state: Arc<dyn StateStore>,
    provider: Arc<dyn DynProvider>,
    known: bool,
    settings: ExecutorConfig,
) -> Fixture {
    fixture_with_scope(state, provider, known, settings, false).await
}
async fn management_fixture(
    state: Arc<dyn StateStore>,
    provider: Arc<dyn DynProvider>,
    known: bool,
    settings: ExecutorConfig,
) -> Fixture {
    fixture_with_scope(state, provider, known, settings, true).await
}
async fn fixture_with_scope(
    state: Arc<dyn StateStore>,
    provider: Arc<dyn DynProvider>,
    known: bool,
    settings: ExecutorConfig,
    reserve_execution: bool,
) -> Fixture {
    let clock = Arc::new(ManualClock::new(
        chrono::DateTime::from_timestamp_millis(100).unwrap(),
    ));
    let coordinator = AuthorityCoordinator::initialize(
        state.clone(),
        "city",
        "tenant",
        CoordinatorLimits::default(),
    )
    .await
    .unwrap();
    if reserve_execution {
        coordinator
            .reserve_scope(acteon_governance::ScopePurpose::Execution)
            .await
            .unwrap();
    }
    let effects = vec![bound(provider, known).effect().clone()];
    let limits = RootBudgetLimits {
        max_units: 4,
        max_concurrent: 2,
        deadline_ms: 10_000,
    };
    let ceiling = PermitIssuanceCeiling {
        issuer: PrincipalIdentity::new("issuer", PrincipalKind::Human).unwrap(),
        subjects: vec![actor()],
        effects: effects.clone(),
        valid_from_ms: 0,
        limits: limits.clone(),
    };
    coordinator
        .publish_permit(
            "issue",
            ExecutionPermit {
                id: "permit".into(),
                revision: 1,
                subject: actor(),
                effects: effects.clone(),
                valid_from_ms: 0,
                limits: limits.clone(),
            },
            0,
            &ceiling,
            &coordinator.snapshot().await.unwrap().stamp(),
            "reviewed",
            100,
        )
        .await
        .unwrap();
    let contexts = Arc::new(
        TrustedContextStore::new(
            state.clone(),
            coordinator.clone(),
            "domain".into(),
            "k1".into(),
            vec![ContextSigningKey::new("k1".into(), vec![1; 32]).unwrap()],
        )
        .unwrap(),
    );
    let action = Action::new(
        "city",
        "tenant",
        "original",
        "work",
        serde_json::json!({"value":1.000_000_000_000_000_2,"secret":"request-secret"}),
    );
    let context = contexts
        .capture_permitted_root(
            RootContextAdmission {
                handle: ExecutionContextHandle::new(),
                binding: ContextBinding {
                    execution_id: uuid::Uuid::new_v4(),
                    principal: actor(),
                    request_digest: governed_provider_input_digest(&action).unwrap(),
                },
                credential_id: "key".into(),
                auth_method: "api_key".into(),
                accepted_ceiling_revision: "placeholder".into(),
                accepted_effects: effects,
                deadline_ms: 10_000,
                evaluated_authority: coordinator.snapshot().await.unwrap().stamp(),
            },
            &references(),
            limits,
            clock.as_ref(),
        )
        .await
        .unwrap();
    Fixture {
        state,
        coordinator,
        contexts,
        clock,
        reference: context.reference().unwrap(),
        action,
        settings,
        known,
    }
}
fn attempt(root: uuid::Uuid, ordinal: u32) -> String {
    uuid::Uuid::new_v5(&root, &ordinal.to_be_bytes()).to_string()
}
fn key(_f: &Fixture, kind: &str, id: String) -> StateKey {
    StateKey::new("city", "tenant", KeyKind::Custom(kind.into()), id)
}
fn completed(status: &GovernedProviderStatus) {
    assert!(matches!(
        status,
        GovernedProviderStatus::Completed {
            outcome: ActionOutcome::Executed(_)
        }
    ));
}

fn foreign_envelope(
    ceiling: FederationGrantCeiling,
    ingress_effect: acteon_governance::context::AcceptedEffect,
    effect: acteon_governance::context::AcceptedEffect,
    limits: RootBudgetLimits,
) -> FederationEnvelope {
    FederationEnvelope::new(
        "foreign-job-1",
        "partner-key-2026",
        1,
        "partner.example",
        "acteon.city.example",
        "partner-ed25519-1",
        1,
        90,
        100,
        5_000,
        ceiling.source,
        ceiling.target,
        ceiling.agent_resource,
        ceiling.binding_digest,
        ceiling.skill,
        ingress_effect,
        vec![effect],
        limits,
        1,
    )
}

async fn federated_invocation(
    fixture: &mut Fixture,
    signer: &FederationEnvelopeSigner,
) -> (SignedFederationInvocation, FederationTrust) {
    let message = TaskMessage::text("foreign-message-1", TaskRole::User, "inspect incident");
    fixture.action.payload = serde_json::json!({"a2a_message":message});
    let effect = bound(Arc::new(Counting::new(Mode::Success)), fixture.known)
        .effect()
        .clone();
    let agent_resource =
        ResourceRef::new(ResourceKind::Agent, "city", "tenant", "local-worker").unwrap();
    let mut ingress_resources = vec![agent_resource.clone()];
    ingress_resources.extend(effect.resources.clone());
    ingress_resources.sort();
    let ingress_effect = acteon_governance::context::AcceptedEffect {
        operation: "agent.invoke".into(),
        resources: ingress_resources,
    };
    let limits = RootBudgetLimits {
        max_units: 4,
        max_concurrent: 1,
        deadline_ms: 5_000,
    };
    let ceiling = FederationGrantCeiling {
        source: PrincipalIdentity::new("foreign-agent", PrincipalKind::Agent).unwrap(),
        target: actor(),
        agent_resource: agent_resource.clone(),
        binding_digest: "a".repeat(64),
        skill: "work".into(),
        ingress_effect: ingress_effect.clone(),
        effects: vec![effect.clone()],
        limits: limits.clone(),
        max_depth: 1,
    };
    let trust = FederationTrust {
        id: "partner-key-2026".into(),
        revision: 1,
        foreign_domain: "partner.example".into(),
        local_audience: "acteon.city.example".into(),
        key_id: "partner-ed25519-1".into(),
        verifying_key: signer.verifying_key_hex(),
        minimum_issuer_epoch: 1,
        max_revocation_staleness_ms: 5_000,
        max_clock_skew_ms: 20,
        valid_from_ms: 0,
        deadline_ms: 10_000,
        approved: vec![ceiling.clone()],
    };
    let issuance = FederationTrustIssuanceCeiling {
        issuer: PrincipalIdentity::new("federation-admin", PrincipalKind::Human).unwrap(),
        approved: vec![trust.clone()],
        valid_from_ms: 0,
        deadline_ms: 10_000,
    };
    let published_trust = trust.clone();
    fixture
        .coordinator
        .publish_federation_trust(EvaluatedFederationTrustPublication {
            change_id: "publish-partner-key",
            trust,
            expected_revision: 0,
            ceiling: &issuance,
            evaluated_authority: &fixture.coordinator.snapshot().await.unwrap().stamp(),
            reason: "reviewed test partner",
            clock: fixture.clock.as_ref(),
        })
        .await
        .unwrap();
    let envelope = foreign_envelope(ceiling, ingress_effect, effect, limits);
    let imported = fixture
        .coordinator
        .import_federated_delegation(FederatedDelegationImport {
            signed: &signer.sign(&envelope).unwrap(),
            expected_authority: &fixture.coordinator.snapshot().await.unwrap().stamp(),
            clock: fixture.clock.as_ref(),
        })
        .await
        .unwrap();
    let invocation = signer
        .sign_invocation(&FederationInvocation::new(
            "foreign-invocation-1",
            FederationImportReference {
                id: imported.id,
                envelope_digest: imported.envelope_digest,
            },
            message,
            100,
            4_900,
        ))
        .unwrap();
    (invocation, published_trust)
}

struct HttpProvider {
    client: reqwest::Client,
    url: String,
}
#[async_trait]
impl DynProvider for HttpProvider {
    fn name(&self) -> &'static str {
        "selected"
    }
    async fn execute(&self, action: &Action) -> Result<ProviderResponse, ProviderError> {
        let response = self
            .client
            .post(&self.url)
            .json(action)
            .send()
            .await
            .map_err(|_| ProviderError::Connection("HTTP response unavailable".into()))?;
        let body = response
            .json::<serde_json::Value>()
            .await
            .map_err(|_| ProviderError::Connection("HTTP result unavailable".into()))?;
        Ok(ProviderResponse::success(body))
    }
    async fn health_check(&self) -> Result<(), ProviderError> {
        Ok(())
    }
}

#[allow(clippy::too_many_lines)] // Keep the ordered multi-client contract in one test scenario.
async fn independent_provider_contract(state: Arc<dyn StateStore>, peer: Arc<dyn StateStore>) {
    use acteon_executor::governed::reconciliation::{ProviderFinality, RECONCILIATION_KIND};
    use acteon_governance::context::CONTEXT_KIND;
    let provider = Arc::new(Counting::new(Mode::Block));
    let f = Arc::new(fixture(state.clone(), provider.clone(), false, config()).await);
    let coordinator = AuthorityCoordinator::connect(peer.clone(), "city", "tenant")
        .await
        .unwrap();
    let contexts = Arc::new(
        TrustedContextStore::new(
            peer.clone(),
            coordinator.clone(),
            "domain".into(),
            "k1".into(),
            vec![ContextSigningKey::new("k1".into(), vec![1; 32]).unwrap()],
        )
        .unwrap(),
    );
    let replacement = GovernedProviderExecutor::new(
        peer.clone(),
        coordinator,
        contexts,
        bound(provider.clone(), false),
        config(),
        f.clock.clone(),
        None,
    )
    .unwrap();
    let task = {
        let f = f.clone();
        let provider = provider.clone();
        tokio::spawn(async move {
            f.driver(provider, None)
                .execute(&f.reference, &references(), &f.action, &actor())
                .await
        })
    };
    tokio::time::timeout(Duration::from_secs(5), provider.entered.notified())
        .await
        .unwrap();
    assert!(matches!(
        replacement
            .execute(&f.reference, &references(), &f.action, &actor())
            .await
            .unwrap()
            .status,
        GovernedProviderStatus::InFlight { .. }
    ));
    let id = attempt(f.reference.execution_id(), 0);
    let initial = f.coordinator.snapshot().await.unwrap();
    let seal = initial.starts[&id].operation_evidence.clone().unwrap();
    assert_eq!(seal.id, f.reference.execution_id().to_string());
    let envelope = peer
        .get(&key(&f, OPERATION_KIND, seal.id.clone()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        seal.digest,
        format!("{:x}", Sha256::digest(envelope.as_bytes()))
    );
    let observer = replacement
        .with_trusted_reconciliation_verifier(finality_verifier())
        .unwrap();
    let pending = observer
        .reconciliation_attempt(&f.reference, &actor())
        .await
        .unwrap()
        .unwrap();
    f.coordinator
        .change(
            "cancel",
            AuthorityChange::CancelExecution {
                execution_id: f.reference.execution_id().to_string(),
            },
            "host",
            "stop further work",
        )
        .await
        .unwrap();
    let proof = finality_proof(
        pending,
        ProviderFinality::Completed {
            response: ProviderResponse::success(
                serde_json::json!({"external_receipt":"committed"}),
            ),
        },
    );
    completed(
        &observer
            .reconcile(&f.reference, &actor(), &proof)
            .await
            .unwrap()
            .status,
    );
    provider.release.add_permits(1);
    completed(
        &tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .status,
    );
    // Expire authority only after the late worker has returned. Advancing the
    // manual clock while it is blocked also expires its provider timeout;
    // remote backend awaits can then return the earlier uncertain receipt.
    // Historical replay must still preserve the accepted finality after expiry.
    f.clock.advance_to(Duration::from_secs(20)).unwrap();
    completed(
        &observer
            .reconcile(&f.reference, &actor(), &proof)
            .await
            .unwrap()
            .status,
    );
    let restarted_coordinator = AuthorityCoordinator::connect(peer.clone(), "city", "tenant")
        .await
        .unwrap();
    let restarted_contexts = Arc::new(
        TrustedContextStore::new(
            peer.clone(),
            restarted_coordinator.clone(),
            "domain".into(),
            "k1".into(),
            vec![ContextSigningKey::new("k1".into(), vec![1; 32]).unwrap()],
        )
        .unwrap(),
    );
    let restarted = GovernedProviderExecutor::new(
        peer.clone(),
        restarted_coordinator.clone(),
        restarted_contexts,
        bound(provider.clone(), false),
        config(),
        f.clock.clone(),
        None,
    )
    .unwrap();
    completed(
        &restarted
            .inspect(&f.reference, &actor())
            .await
            .unwrap()
            .unwrap()
            .status,
    );
    let record = restarted
        .reconciliation_record(&f.reference, &actor())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record.attempt_id, id);
    assert!(record.original_evidence.is_none());
    let snapshot = restarted_coordinator.snapshot().await.unwrap();
    let root = &snapshot.roots[&f.reference.execution_id().to_string()];
    assert!(root.cancelled);
    assert_eq!((root.spent_units, root.active_attempts), (1, 0));
    assert_eq!(snapshot.starts[&id].operation_evidence, Some(seal));
    assert!(snapshot.starts[&id].evidence.is_none()); // late worker cannot replace finality
    let archive = HistoricalProviderStore::new(
        peer.clone(),
        restarted_coordinator.clone(),
        f.contexts.clone(),
        None,
    );
    let historical = archive
        .inspect(&f.reference, &actor())
        .await
        .unwrap()
        .unwrap();
    completed(&historical.receipt.status);
    assert_eq!(historical.operation_integrity, OperationIntegrity::Sealed);
    assert!(historical.cancellation_fenced);
    assert_eq!(
        historical.metadata.unwrap().original_action_id,
        f.action.id.to_string()
    );
    assert!(historical.attempts[0].reconciliation.is_some());
    // A separate client cannot rewrite original delivery identity behind the reader.
    let operation_key = key(&f, OPERATION_KIND, f.reference.execution_id().to_string());
    let mut modified: serde_json::Value = serde_json::from_str(&envelope).unwrap();
    modified["action"]["id"] = serde_json::json!(uuid::Uuid::new_v4().to_string());
    peer.set(
        &operation_key,
        &serde_json::to_string(&modified).unwrap(),
        None,
    )
    .await
    .unwrap();
    assert!(matches!(
        restarted.inspect(&f.reference, &actor()).await,
        Err(GovernedProviderError::Conflict)
    ));
    peer.set(&operation_key, &envelope, None).await.unwrap();
    completed(
        &restarted
            .inspect(&f.reference, &actor())
            .await
            .unwrap()
            .unwrap()
            .status,
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    for (kind, id) in [
        (COORDINATOR_KIND, "authority".to_string()),
        (CONTEXT_KIND, f.reference.context_id().to_string()),
        (OPERATION_KIND, f.reference.execution_id().to_string()),
        (RESULT_KIND, attempt(f.reference.execution_id(), 0)),
        (RECONCILIATION_KIND, attempt(f.reference.execution_id(), 0)),
    ] {
        assert!(peer.delete(&key(&f, kind, id)).await.unwrap());
    }
}

async fn bind_credential(f: &mut Fixture, provider: Arc<dyn DynProvider>) {
    use acteon_governance::credential::{CredentialAuthority, CredentialReference};
    let effects = vec![bound(provider, f.known).effect().clone()];
    let budget = RootBudgetLimits {
        max_units: 4,
        max_concurrent: 2,
        deadline_ms: 10_000,
    };
    let issuance = PermitIssuanceCeiling {
        issuer: PrincipalIdentity::new("issuer", PrincipalKind::Human).unwrap(),
        subjects: vec![actor()],
        effects: effects.clone(),
        valid_from_ms: 0,
        limits: budget.clone(),
    };
    f.coordinator
        .publish_credential(
            "credential-issue",
            CredentialAuthority {
                ceiling: ExecutionPermit {
                    id: "key".into(),
                    revision: 1,
                    subject: actor(),
                    effects: effects.clone(),
                    valid_from_ms: 0,
                    limits: budget.clone(),
                },
                auth_method: "api_key".into(),
                execution_enabled: true,
            },
            0,
            &issuance,
            &f.coordinator.snapshot().await.unwrap().stamp(),
            "reviewed",
            100,
        )
        .await
        .unwrap();
    let context = f
        .contexts
        .capture_credentialed_root(
            RootContextAdmission {
                handle: ExecutionContextHandle::new(),
                binding: ContextBinding {
                    execution_id: uuid::Uuid::new_v4(),
                    principal: actor(),
                    request_digest: governed_provider_input_digest(&f.action).unwrap(),
                },
                credential_id: "key".into(),
                auth_method: "api_key".into(),
                accepted_ceiling_revision: "placeholder".into(),
                accepted_effects: effects,
                deadline_ms: 10_000,
                evaluated_authority: f.coordinator.snapshot().await.unwrap().stamp(),
            },
            &references(),
            CredentialReference {
                id: "key".into(),
                accepted_revision: 1,
            },
            budget,
            f.clock.as_ref(),
        )
        .await
        .unwrap();
    f.reference = context.reference().unwrap();
}

async fn mediated(
    mediator: &GovernedProviderMediator,
    action: &Action,
    selected: &Arc<dyn DynProvider>,
    authority: Option<&ProviderExecutionAuthority>,
) -> ActionOutcome {
    mediator
        .execute(ProviderInvocation {
            action,
            selected,
            authority,
            context: None,
            origin: ProviderInvocationOrigin::Dispatch,
        })
        .await
}
fn mediation_code(outcome: ActionOutcome) -> String {
    let ActionOutcome::Failed(error) = outcome else {
        panic!("expected refusal")
    };
    assert!(!error.retryable);
    error.code
}

fn finality_verifier()
-> Arc<dyn acteon_executor::governed::reconciliation::ProviderReconciliationVerifier> {
    use acteon_executor::governed::reconciliation::HmacFinalityVerifier;
    Arc::new(
        HmacFinalityVerifier::new_trusted(
            "provider-finality-v1",
            std::collections::BTreeMap::from([("issuer-key".into(), vec![47; 32])]),
        )
        .unwrap(),
    )
}
fn finality_proof(
    attempt: acteon_executor::governed::reconciliation::ReconciliationAttempt,
    finality: acteon_executor::governed::reconciliation::ProviderFinality,
) -> Vec<u8> {
    acteon_executor::governed::reconciliation::sign_finality_receipt(
        attempt,
        finality,
        "provider-finality-v1",
        "issuer-key",
        &[47; 32],
    )
    .unwrap()
}

fn assert_public_history_wire(
    history: &acteon_executor::governed::history::HistoricalProviderReceipt,
) {
    let wire = serde_json::to_value(history).unwrap();
    let public: acteon_core::ProviderExecutionHistory =
        serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(serde_json::to_value(public).unwrap(), wire);
}

async fn pause_original_ack(
    f: &Fixture,
    faults: &FaultStore,
    worker: GovernedProviderExecutor,
) -> (
    tokio::task::JoinHandle<
        Result<acteon_executor::governed::GovernedProviderReceipt, GovernedProviderError>,
    >,
    tokio::sync::oneshot::Sender<()>,
) {
    let initial = faults.consumed();
    let (reached, resume) = faults
        .pause_next_read(
            KeyKind::Custom(RESULT_KIND.into()),
            acteon_state::testing::faults::ReadOperation::Get,
            FaultTiming::Before,
        )
        .unwrap();
    let context = f.reference.clone();
    let action = f.action.clone();
    let running = tokio::spawn(async move {
        worker
            .execute(&context, &references(), &action, &actor())
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), reached)
        .await
        .unwrap()
        .unwrap();
    let release = faults
        .pause_next(
            KeyKind::Custom(COORDINATOR_KIND.into()),
            WriteOperation::CompareAndSwap,
            FaultTiming::Before,
        )
        .unwrap();
    resume.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while faults.consumed() < initial + 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    (running, release)
}

async fn assert_coordinator_unchanged(
    f: &Fixture,
    expected: &acteon_governance::CoordinatorSnapshot,
) {
    assert_eq!(
        serde_json::to_value(f.coordinator.snapshot().await.unwrap()).unwrap(),
        serde_json::to_value(expected).unwrap()
    );
}

async fn reconciliation_policy(
    f: &Fixture,
) -> acteon_governance::reconciliation::ReconciliationCeiling {
    let state = f.coordinator.snapshot().await.unwrap();
    acteon_governance::reconciliation::ReconciliationCeiling {
        actor: PrincipalIdentity::new("operator", PrincipalKind::Human).unwrap(),
        subjects: vec![actor().id().into()],
        resources: state.starts[&attempt(f.reference.execution_id(), 0)]
            .resources
            .iter()
            .cloned()
            .collect(),
        valid_from_ms: 0,
        deadline_ms: 10_000,
    }
}
fn reconciliation_authorization<'a>(
    policy: &'a acteon_governance::reconciliation::ReconciliationCeiling,
    stamp: &'a acteon_governance::AuthorityStamp,
    clock: &'a ManualClock,
) -> acteon_governance::reconciliation::ReconciliationAuthorization<'a> {
    acteon_governance::reconciliation::ReconciliationAuthorization {
        ceiling: policy,
        evaluated_authority: stamp,
        clock,
        guard: None,
    }
}
async fn management_proof(
    f: &Fixture,
    driver: &GovernedProviderExecutor,
    policy: &acteon_governance::reconciliation::ReconciliationCeiling,
    stamp: &acteon_governance::AuthorityStamp,
) -> Vec<u8> {
    let descriptor = driver
        .reconciliation_attempt_evaluated(
            &f.reference,
            &actor(),
            0,
            reconciliation_authorization(policy, stamp, &f.clock),
        )
        .await
        .unwrap();
    finality_proof(
        descriptor,
        acteon_executor::governed::reconciliation::ProviderFinality::NoEffect {
            reason: "qualified external source fenced the attempt".into(),
        },
    )
}

fn retired_reconciliation_store(
    f: &Fixture,
    digest: String,
    verifier: Arc<dyn acteon_executor::governed::reconciliation::ProviderReconciliationVerifier>,
    encryptor: Option<Arc<PayloadEncryptor>>,
) -> acteon_executor::governed::reconciliation::ProviderReconciliationStore {
    acteon_executor::governed::reconciliation::ProviderReconciliationStore::new_trusted(
        f.state.clone(),
        f.coordinator.clone(),
        f.contexts.clone(),
        f.clock.clone(),
        encryptor,
        std::collections::BTreeMap::from([(digest, verifier)]),
    )
    .unwrap()
}

struct ReconciliationFreshness(std::sync::atomic::AtomicBool);
#[async_trait]
impl acteon_governance::reconciliation::ReconciliationAuthorityGuard for ReconciliationFreshness {
    async fn check_current(&self) -> Result<(), acteon_governance::CoordinationError> {
        if self.0.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err(acteon_governance::CoordinationError::Restricted)
        }
    }
}
struct SourceRevokingVerifier {
    freshness: Arc<ReconciliationFreshness>,
    qualified: Arc<dyn acteon_executor::governed::reconciliation::ProviderReconciliationVerifier>,
}
impl acteon_executor::governed::reconciliation::ProviderReconciliationVerifier
    for SourceRevokingVerifier
{
    fn revision(&self) -> &str {
        self.qualified.revision()
    }
    fn verify(
        &self,
        attempt: &acteon_executor::governed::reconciliation::ReconciliationAttempt,
        proof: &[u8],
    ) -> Result<acteon_executor::governed::reconciliation::ProviderFinality, GovernedProviderError>
    {
        let finality = self.qualified.verify(attempt, proof)?;
        self.freshness.0.store(false, Ordering::SeqCst);
        Ok(finality)
    }
}

mod delivery_and_recovery;
mod history;
mod reconciliation;
mod retries_and_abort;
