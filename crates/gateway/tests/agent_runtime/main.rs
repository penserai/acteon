//! Actual governed provider calls behind durable agent-task acceptance.
use acteon_core::{
    Action, AgentCard, PauseKind, PrincipalIdentity, PrincipalKind, ProviderResponse, ResourceKind,
    ResourceRef, Skill, StreamEventType, TASK_CHALLENGE_ID_METADATA_KEY, TaskMessage, TaskRole,
    TaskState, bus_agent_card::Interface,
};
use acteon_executor::{
    ExecutorConfig, RetryStrategy,
    delegation::{ApprovedPeerBinding, ApprovedServicePlan},
    governed::{
        BoundProvider, GovernedProviderError, GovernedProviderStatus,
        abort::{ProviderAbortAdapter, ProviderAbortDisposition, ProviderAbortStatus},
        governed_provider_input_digest,
        reconciliation::{
            HmacFinalityVerifier, ProviderFinality, ProviderReconciliationVerifier,
            ReconciliationAttempt, sign_finality_receipt,
        },
    },
};
use acteon_gateway::{
    TaskEngine, TaskScope,
    agent_runtime::{
        ACCEPTANCE_KIND, AgentProviderRuntime, AgentRuntimeDependencies, CONTINUATION_KIND,
        accepted_agent_requires_federation_authentication,
    },
};
use acteon_governance::{
    AuthorityChange, AuthorityCoordinator, CoordinatorLimits, RootBudgetLimits,
    context::{
        AcceptedEffect, ContextBinding, ContextSigningKey, DelegatedContextAdmission,
        DelegatingRootAdmission, ExecutionContextHandle, RootContextAdmission, TrustedContextStore,
        VerifiedExecutionContext,
    },
    credential::{CredentialAuthority, CredentialReference},
    delegation_policy::{
        DelegationGrant, DelegationGrantReference, DelegationIssuanceCeiling,
        EvaluatedDelegationPublication,
    },
    federation::{
        EvaluatedFederationTrustPublication, FederatedDelegationImport, FederationEnvelope,
        FederationEnvelopeSigner, FederationGrantCeiling, FederationImportReference,
        FederationInvocation, FederationTrust, FederationTrustIssuanceCeiling,
        SignedFederationInvocation,
    },
    permit::{ExecutionPermit, PermitIssuanceCeiling, PermitReference},
};
use acteon_provider::{DynProvider, ProviderError};
use acteon_state::{
    KeyKind, StateKey, StateStore,
    testing::faults::{FaultStore, FaultTiming, WriteOperation},
};
use acteon_state_memory::MemoryStateStore;
use acteon_time::{Clock, ManualClock};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
fn actor(id: &str) -> PrincipalIdentity {
    PrincipalIdentity::new(
        id,
        if id == "caller" || id == "operator" {
            PrincipalKind::Human
        } else {
            PrincipalKind::Agent
        },
    )
    .unwrap()
}
fn resource(kind: ResourceKind, id: &str) -> ResourceRef {
    ResourceRef::new(kind, "city", "tenant", id).unwrap()
}
fn limits() -> RootBudgetLimits {
    RootBudgetLimits {
        max_units: 3,
        max_concurrent: 1,
        deadline_ms: 10_000,
    }
}
fn permits(id: &str) -> Vec<PermitReference> {
    vec![PermitReference {
        id: format!("{id}-permit"),
        accepted_revision: 1,
    }]
}
fn credential(id: &str) -> CredentialReference {
    CredentialReference {
        id: format!("{id}-key"),
        accepted_revision: 1,
    }
}
fn reference(id: &str) -> DelegationGrantReference {
    DelegationGrantReference {
        id: id.into(),
        accepted_revision: 1,
    }
}
fn issuer(grant: &DelegationGrant) -> DelegationIssuanceCeiling {
    DelegationIssuanceCeiling {
        issuer: actor("operator"),
        sources: vec![grant.source.clone()],
        targets: vec![grant.target.clone()],
        binding_digests: vec![grant.binding_digest.clone()],
        ingress_effects: vec![grant.ingress_effect.clone()],
        effects: grant.effects.clone(),
        valid_from_ms: 0,
        limits: limits(),
        max_depth: 3,
    }
}
async fn publish_actor(coordinator: &AuthorityCoordinator, id: &str, effects: Vec<AcceptedEffect>) {
    let ceiling = PermitIssuanceCeiling {
        issuer: actor("operator"),
        subjects: vec![actor(id)],
        effects: effects.clone(),
        valid_from_ms: 0,
        limits: limits(),
    };
    let permit = ExecutionPermit {
        id: format!("{id}-permit"),
        revision: 1,
        subject: actor(id),
        effects,
        valid_from_ms: 0,
        limits: limits(),
    };
    coordinator
        .publish_permit(
            &format!("{id}-issue"),
            permit.clone(),
            0,
            &ceiling,
            &coordinator.snapshot().await.unwrap().stamp(),
            "qualified",
            100,
        )
        .await
        .unwrap();
    coordinator
        .publish_credential(
            &format!("{id}-credential"),
            CredentialAuthority {
                ceiling: ExecutionPermit {
                    id: format!("{id}-key"),
                    ..permit
                },
                auth_method: "api_key".into(),
                execution_enabled: true,
            },
            0,
            &ceiling,
            &coordinator.snapshot().await.unwrap().stamp(),
            "authenticated",
            100,
        )
        .await
        .unwrap();
}
async fn publish_grant(
    coordinator: &AuthorityCoordinator,
    grant: DelegationGrant,
    clock: &ManualClock,
) {
    let ceiling = issuer(&grant);
    coordinator
        .publish_delegation_grant(EvaluatedDelegationPublication {
            change_id: &format!("{}-{}", grant.id, grant.revision),
            expected_revision: grant.revision - 1,
            grant,
            ceiling: &ceiling,
            evaluated_authority: &coordinator.snapshot().await.unwrap().stamp(),
            reason: "approved service",
            clock,
        })
        .await
        .unwrap();
}
async fn admission(
    coordinator: &AuthorityCoordinator,
    id: &str,
    effects: Vec<AcceptedEffect>,
) -> RootContextAdmission {
    RootContextAdmission {
        handle: ExecutionContextHandle::new(),
        binding: ContextBinding {
            execution_id: uuid::Uuid::new_v4(),
            principal: actor(id),
            request_digest: if id == "caller" { "a" } else { "b" }.repeat(64),
        },
        credential_id: format!("{id}-key"),
        auth_method: "api_key".into(),
        accepted_ceiling_revision: "host".into(),
        accepted_effects: effects,
        deadline_ms: 10_000,
        evaluated_authority: coordinator.snapshot().await.unwrap().stamp(),
    }
}

struct Counter {
    calls: AtomicUsize,
    payloads: std::sync::Mutex<Vec<serde_json::Value>>,
    ambiguous: bool,
    blocking: AtomicBool,
    entered: tokio::sync::Notify,
    release: tokio::sync::Semaphore,
}

struct FinalityAbort {
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl ProviderAbortAdapter for FinalityAbort {
    fn revision(&self) -> &'static str {
        "abort-v1"
    }

    async fn abort(
        &self,
        attempt: &ReconciliationAttempt,
    ) -> Result<ProviderAbortDisposition, GovernedProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(ProviderAbortDisposition::FinalityProof(
            sign_finality_receipt(
                attempt.clone(),
                ProviderFinality::NoEffect {
                    reason: "peer fenced the exact attempt".into(),
                },
                "finality-v1",
                "provider",
                &[17; 32],
            )?,
        ))
    }
}

fn finality_verifier() -> Arc<dyn ProviderReconciliationVerifier> {
    Arc::new(
        HmacFinalityVerifier::new_trusted(
            "finality-v1",
            std::collections::BTreeMap::from([("provider".into(), vec![17; 32])]),
        )
        .unwrap(),
    )
}
#[async_trait::async_trait]
impl DynProvider for Counter {
    fn name(&self) -> &'static str {
        "pager"
    }
    async fn execute(&self, action: &Action) -> Result<ProviderResponse, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.payloads.lock().unwrap().push(action.payload.clone());
        self.entered.notify_one();
        if self.blocking.load(Ordering::SeqCst) {
            self.release.acquire().await.unwrap().forget();
        }
        if self.ambiguous {
            return Err(ProviderError::Connection("reply lost".into()));
        }
        Ok(ProviderResponse::success(action.payload.clone()))
    }
    async fn health_check(&self) -> Result<(), ProviderError> {
        Ok(())
    }
}
struct Fixture {
    state: Arc<FaultStore>,
    coordinator: AuthorityCoordinator,
    contexts: Arc<TrustedContextStore>,
    clock: Arc<ManualClock>,
    counter: Arc<Counter>,
    bound: BoundProvider,
    card: AgentCard,
    parent: VerifiedExecutionContext,
    child: VerifiedExecutionContext,
    message: TaskMessage,
}
impl Fixture {
    fn binding(card: &AgentCard, bound: &BoundProvider) -> ApprovedPeerBinding {
        let ingress = AcceptedEffect {
            operation: "agent.invoke".into(),
            resources: std::iter::once(resource(ResourceKind::Agent, "notifier"))
                .chain(bound.effect().resources.iter().cloned())
                .collect(),
        };
        ApprovedPeerBinding::new_service_trusted(
            card,
            actor("worker"),
            "notify",
            "https://peer.example/a2a",
            "rest",
            ingress,
            ApprovedServicePlan::new_trusted(
                vec![bound.effect().clone()],
                vec![bound.effect().clone()],
            )
            .unwrap(),
        )
        .unwrap()
    }
    fn create_runtime(
        state: Arc<dyn StateStore>,
        coordinator: AuthorityCoordinator,
        contexts: Arc<TrustedContextStore>,
        clock: Arc<ManualClock>,
        card: &AgentCard,
        bound: &BoundProvider,
    ) -> AgentProviderRuntime {
        AgentProviderRuntime::new_trusted(
            AgentRuntimeDependencies {
                state,
                coordinator,
                contexts,
                clock,
                stream_tx: None,
                audit: None,
                encryptor: None,
            },
            Self::binding(card, bound),
            bound.clone(),
            ExecutorConfig {
                max_retries: 0,
                max_concurrent: 1,
                execution_timeout: Duration::from_secs(1),
                retry_strategy: RetryStrategy::Constant {
                    delay: Duration::ZERO,
                },
            },
        )
        .unwrap()
    }
    fn runtime(&self) -> AgentProviderRuntime {
        Self::create_runtime(
            self.state.clone(),
            self.coordinator.clone(),
            self.contexts.clone(),
            self.clock.clone(),
            &self.card,
            &self.bound,
        )
    }
    fn runtime_with_stream(
        &self,
        stream_tx: tokio::sync::broadcast::Sender<acteon_core::StreamEvent>,
    ) -> AgentProviderRuntime {
        AgentProviderRuntime::new_trusted(
            AgentRuntimeDependencies {
                state: self.state.clone(),
                coordinator: self.coordinator.clone(),
                contexts: self.contexts.clone(),
                clock: self.clock.clone(),
                stream_tx: Some(stream_tx),
                audit: None,
                encryptor: None,
            },
            Self::binding(&self.card, &self.bound),
            self.bound.clone(),
            ExecutorConfig {
                max_retries: 0,
                max_concurrent: 1,
                execution_timeout: Duration::from_secs(1),
                retry_strategy: RetryStrategy::Constant {
                    delay: Duration::ZERO,
                },
            },
        )
        .unwrap()
    }
    async fn new(ambiguous: bool) -> Self {
        Self::new_with_state(
            Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new()))),
            ambiguous,
        )
        .await
    }
    // Keep the complete source/recipient authority fixture in one setup routine.
    #[allow(clippy::too_many_lines)]
    async fn new_with_state(state: Arc<FaultStore>, ambiguous: bool) -> Self {
        let coordinator = AuthorityCoordinator::initialize(
            state.clone(),
            "city",
            "tenant",
            CoordinatorLimits::default(),
        )
        .await
        .unwrap();
        coordinator
            .reserve_scope(acteon_governance::ScopePurpose::Execution)
            .await
            .unwrap();
        let clock = Arc::new(ManualClock::new(
            chrono::DateTime::from_timestamp_millis(100).unwrap(),
        ));
        let contexts = Arc::new(
            TrustedContextStore::new(
                state.clone(),
                coordinator.clone(),
                "city-domain".into(),
                "key".into(),
                vec![ContextSigningKey::new("key".into(), vec![7; 32]).unwrap()],
            )
            .unwrap(),
        );
        let counter = Arc::new(Counter {
            calls: AtomicUsize::new(0),
            payloads: std::sync::Mutex::new(Vec::new()),
            ambiguous,
            blocking: AtomicBool::new(false),
            entered: tokio::sync::Notify::new(),
            release: tokio::sync::Semaphore::new(0),
        });
        let bound = BoundProvider::new_trusted(
            counter.clone(),
            &resource(ResourceKind::Endpoint, "pager-v1"),
            "notify",
            "reviewed-v1",
            vec![],
        )
        .unwrap()
        .qualify_for_catalog()
        .unwrap();
        let mut card = AgentCard::new("notifier", "city", "tenant", "Notifier", "v1");
        card.skills.push(Skill::new("notify"));
        card.interfaces.push(Interface {
            kind: "rest".into(),
            url: "https://peer.example/a2a".into(),
        });
        let binding = Self::binding(&card, &bound);
        let ingress = AcceptedEffect {
            operation: "agent.invoke".into(),
            resources: std::iter::once(resource(ResourceKind::Agent, "notifier"))
                .chain(bound.effect().resources.iter().cloned())
                .collect(),
        };
        publish_actor(&coordinator, "caller", vec![ingress.clone()]).await;
        publish_actor(&coordinator, "worker", vec![bound.effect().clone()]).await;
        let grant = DelegationGrant {
            id: "service".into(),
            revision: 1,
            source: actor("caller"),
            target: actor("worker"),
            agent_resource: resource(ResourceKind::Agent, "notifier"),
            binding_digest: binding.digest().into(),
            skill: "notify".into(),
            ingress_effect: ingress.clone(),
            effects: vec![bound.effect().clone()],
            valid_from_ms: 0,
            limits: limits(),
            max_depth: 3,
        };
        publish_grant(&coordinator, grant, &clock).await;
        let parent = contexts
            .capture_delegating_root(DelegatingRootAdmission {
                admission_key: "root",
                admission: admission(&coordinator, "caller", vec![ingress]).await,
                permits: &permits("caller"),
                credential: credential("caller"),
                grants: vec![reference("service")],
                limits: limits(),
                representation: None,
                clock: clock.as_ref(),
            })
            .await
            .unwrap();
        let message = TaskMessage::text("request-1", TaskRole::User, "Notify the operator");
        let runtime = Self::create_runtime(
            state.clone(),
            coordinator.clone(),
            contexts.clone(),
            clock.clone(),
            &card,
            &bound,
        );
        let action = runtime.prepare_message(&message).unwrap();
        let mut recipient = admission(&coordinator, "worker", vec![bound.effect().clone()]).await;
        recipient.binding.request_digest = governed_provider_input_digest(&action).unwrap();
        let child = contexts
            .capture_delegated_child(DelegatedContextAdmission {
                admission_key: "notify-input",
                parent: &parent,
                parent_permits: &permits("caller"),
                grant: reference("service"),
                binding_digest: binding.digest(),
                recipient,
                recipient_permits: &permits("worker"),
                credential: credential("worker"),
                representation: None,
                intent_effects: vec![bound.effect().clone()],
                onward_grants: vec![],
                limits: limits(),
                clock: clock.as_ref(),
            })
            .await
            .unwrap();
        Self {
            state,
            coordinator,
            contexts,
            clock,
            counter,
            bound,
            card,
            parent,
            child,
            message,
        }
    }
    async fn accept(&self, runtime: &AgentProviderRuntime) -> acteon_core::Task {
        runtime
            .accept(&self.child, &permits("worker"), &self.message)
            .await
            .unwrap()
    }

    async fn pause_first_invocation(&self) -> (acteon_core::Task, String) {
        self.counter.blocking.store(true, Ordering::SeqCst);
        let runtime = self.runtime();
        self.accept(&runtime).await;
        let id = self.child.execution_id();
        let running = tokio::spawn(async move { Box::pin(runtime.resume(id)).await });
        self.counter.entered.notified().await;
        let engine = TaskEngine::new(self.state.clone()).with_clock(self.clock.clone());
        let (paused, challenge) = engine
            .pause_for_human(
                &TaskScope::new("city", "tenant"),
                &id.to_string(),
                PauseKind::UserInput,
                Some("Which escalation policy should I use?".into()),
                None,
            )
            .await
            .unwrap();
        self.counter.blocking.store(false, Ordering::SeqCst);
        self.counter.release.add_permits(1);
        assert!(running.await.unwrap().is_err());
        assert_eq!(paused.status.state, TaskState::InputRequired);
        (paused, challenge.approval_id)
    }

    fn continuation_response(
        task: &acteon_core::Task,
        challenge_id: &str,
        text: &str,
    ) -> TaskMessage {
        let mut response = TaskMessage::text("response-1", TaskRole::User, text);
        response.task_id = Some(task.id.clone());
        response.context_id.clone_from(&task.context_id);
        response.metadata.insert(
            TASK_CHALLENGE_ID_METADATA_KEY.into(),
            serde_json::Value::String(challenge_id.into()),
        );
        response
    }
}

async fn independent_clients_recover_registered_continuation(
    writer: Arc<dyn StateStore>,
    reader: Arc<dyn StateStore>,
) {
    let f = Fixture::new_with_state(Arc::new(FaultStore::new(writer)), false).await;
    let (paused, challenge_id) = f.pause_first_invocation().await;
    let response = Fixture::continuation_response(&paused, &challenge_id, "Use policy sev-1.");
    f.state
        .fail_next(
            KeyKind::Custom(CONTINUATION_KIND.into()),
            WriteOperation::CheckAndSet,
            FaultTiming::After,
        )
        .unwrap();
    assert!(
        f.runtime()
            .continue_input(f.child.execution_id(), &challenge_id, &response, &f.parent,)
            .await
            .is_err()
    );
    let coordinator = AuthorityCoordinator::connect(reader.clone(), "city", "tenant")
        .await
        .unwrap();
    let contexts = Arc::new(
        TrustedContextStore::new(
            reader.clone(),
            coordinator.clone(),
            "city-domain".into(),
            "key".into(),
            vec![ContextSigningKey::new("key".into(), vec![7; 32]).unwrap()],
        )
        .unwrap(),
    );
    let replacement = Fixture::create_runtime(
        reader,
        coordinator.clone(),
        contexts,
        f.clock.clone(),
        &f.card,
        &f.bound,
    );
    let recovered = Box::pin(replacement.resume(f.child.execution_id()))
        .await
        .unwrap();
    assert_eq!(recovered.task.status.state, TaskState::Completed);
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 2);
    let continuation_id = uuid::Uuid::new_v5(&f.child.execution_id(), challenge_id.as_bytes());
    let snapshot = coordinator.snapshot().await.unwrap();
    assert_eq!(
        snapshot.budget_parents[&continuation_id.to_string()],
        f.child.execution_id().to_string()
    );
    assert_eq!(snapshot.roots[&continuation_id.to_string()].spent_units, 1);
}

async fn signed_federated_message(
    fixture: &Fixture,
) -> (
    SignedFederationInvocation,
    FederationTrust,
    FederationTrustIssuanceCeiling,
) {
    let signer = FederationEnvelopeSigner::from_secret([19; 32]);
    let binding = Fixture::binding(&fixture.card, &fixture.bound);
    let ceiling = FederationGrantCeiling {
        source: actor("foreign-agent"),
        target: actor("worker"),
        agent_resource: resource(ResourceKind::Agent, "notifier"),
        binding_digest: binding.digest().into(),
        skill: "notify".into(),
        ingress_effect: binding.ingress_effect().clone(),
        effects: vec![fixture.bound.effect().clone()],
        limits: limits(),
        max_depth: 1,
    };
    let trust = FederationTrust {
        id: "foreign-key-1".into(),
        revision: 1,
        foreign_domain: "foreign.example".into(),
        local_audience: "acteon.city.example".into(),
        key_id: "foreign-ed25519-1".into(),
        verifying_key: signer.verifying_key_hex(),
        minimum_issuer_epoch: 1,
        max_revocation_staleness_ms: 10_000,
        max_clock_skew_ms: 20,
        valid_from_ms: 0,
        deadline_ms: 11_000,
        approved: vec![ceiling.clone()],
    };
    let issuance = FederationTrustIssuanceCeiling {
        issuer: actor("operator"),
        approved: vec![trust.clone()],
        valid_from_ms: 0,
        deadline_ms: 11_000,
    };
    fixture
        .coordinator
        .publish_federation_trust(EvaluatedFederationTrustPublication {
            change_id: "publish-foreign-key",
            trust: trust.clone(),
            expected_revision: 0,
            ceiling: &issuance,
            evaluated_authority: &fixture.coordinator.snapshot().await.unwrap().stamp(),
            reason: "reviewed foreign domain",
            clock: fixture.clock.as_ref(),
        })
        .await
        .unwrap();
    let envelope = FederationEnvelope::new(
        "foreign-task-1",
        "foreign-key-1",
        1,
        "foreign.example",
        "acteon.city.example",
        "foreign-ed25519-1",
        1,
        90,
        100,
        10_000,
        ceiling.source,
        ceiling.target,
        ceiling.agent_resource,
        ceiling.binding_digest,
        ceiling.skill,
        ceiling.ingress_effect,
        ceiling.effects,
        ceiling.limits,
        1,
    );
    let signed_envelope = signer.sign(&envelope).unwrap();
    let imported = fixture
        .coordinator
        .import_federated_delegation(FederatedDelegationImport {
            signed: &signed_envelope,
            expected_authority: &fixture.coordinator.snapshot().await.unwrap().stamp(),
            clock: fixture.clock.as_ref(),
        })
        .await
        .unwrap();
    let signed_invocation = signer
        .sign_invocation(&FederationInvocation::new(
            "foreign-call-1",
            FederationImportReference {
                id: imported.id,
                envelope_digest: imported.envelope_digest,
            },
            fixture.message.clone(),
            100,
            9_000,
        ))
        .unwrap();
    (signed_invocation, trust, issuance)
}

async fn qualify_registry_fixture(f: &Fixture, revision: u64, digest: String) {
    use acteon_governance::registry::{AgentRegistryIssuanceCeiling, AgentRegistryQualification};
    let q = AgentRegistryQualification {
        agent: resource(ResourceKind::Agent, "notifier"),
        target: actor("worker"),
        revision,
        bindings: std::collections::BTreeMap::from([("notify".into(), digest)]),
    };
    let ceiling = AgentRegistryIssuanceCeiling {
        issuer: actor("operator"),
        approved: vec![q.clone()],
        valid_from_ms: 0,
        deadline_ms: 10_000,
    };
    f.coordinator
        .publish_agent_registry(
            &format!("registry-{revision}"),
            q,
            revision - 1,
            &ceiling,
            &f.coordinator.snapshot().await.unwrap().stamp(),
            "qualified fixed runtime",
            f.clock.as_ref(),
        )
        .await
        .unwrap();
}
async fn retire_registry_fixture(f: &Fixture) {
    f.coordinator
        .change(
            "registry-retire",
            AuthorityChange::RetireAgentRegistry {
                agent: resource(ResourceKind::Agent, "notifier"),
                expected_revision: 1,
            },
            "operator",
            "registry changed",
        )
        .await
        .unwrap();
}

mod continuation_and_recovery;
mod queueing_stop_and_retirement;
