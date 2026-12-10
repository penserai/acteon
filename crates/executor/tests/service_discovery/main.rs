//! Service discovery composes real signed source grants with independent recipient authority.
use acteon_core::{
    Agent, AgentCard, PrincipalIdentity, PrincipalKind, ResourceKind, ResourceRef, Skill, Task,
    TaskMessage, TaskRole, TaskState, bus_agent_card::Interface,
};
use acteon_executor::delegation::{
    ApprovedPeerBinding, ApprovedPeerRegistry, ApprovedServicePlan, DurablePeerTransport,
    PeerAuthorizationDisposition, PeerAuthorizationInput, PeerAuthorizationRequest,
    PeerAuthorizationStatus, PeerCancelDisposition, PeerCancelStatus, PeerCandidateQuery,
    PeerContinuationDisposition, PeerContinuationInput, PeerContinuationRequest,
    PeerContinuationStatus, PeerDiscoveryError, PeerRecipientResolver, PeerSendDisposition,
    PeerSendRequest, PeerSendStatus, PeerSubmissionCapability, PeerTaskObservation,
    PeerTaskRequest, PeerTransportAdapter, PeerTransportDependencies, PeerTransportError,
    RecipientDiscoveryContext,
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
    permit::{ExecutionPermit, PermitIssuanceCeiling, PermitReference, PermittedAttempt},
};
use acteon_state::{KeyKind, StateKey, StateStore};
use acteon_state_memory::MemoryStateStore;
use acteon_time::{Clock, ManualClock};
use std::sync::{
    Arc,
    atomic::{AtomicU8, AtomicUsize, Ordering},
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
fn provider() -> AcceptedEffect {
    AcceptedEffect {
        operation: "provider.execute".into(),
        resources: vec![resource(ResourceKind::Provider, "pager")],
    }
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

fn ingress() -> AcceptedEffect {
    AcceptedEffect {
        operation: "agent.invoke".into(),
        resources: vec![
            resource(ResourceKind::Agent, "responder"),
            provider().resources[0].clone(),
        ],
    }
}
fn card() -> AgentCard {
    let mut card = AgentCard::new("responder", "city", "tenant", "Private service", "v1");
    card.skills.push(Skill::new("notify"));
    card.interfaces.push(Interface {
        kind: "rest".into(),
        url: "https://peer.example/a2a".into(),
    });
    card
}
fn live_agent(clock: &ManualClock) -> Agent {
    let mut agent = Agent::new("responder", "city", "tenant");
    agent.has_agent_card = true;
    agent.last_heartbeat_at = Some(clock.now());
    agent
}
async fn publish_registry(store: &dyn StateStore, agent: &Agent, card: &AgentCard) {
    for (kind, value) in [
        (KeyKind::BusAgent, serde_json::to_string(agent).unwrap()),
        (KeyKind::BusAgentCard, serde_json::to_string(card).unwrap()),
    ] {
        store
            .set(
                &StateKey::new("city", "tenant", kind, "responder"),
                &value,
                None,
            )
            .await
            .unwrap();
    }
}
fn binding(card: &AgentCard, direct: Vec<AcceptedEffect>) -> ApprovedPeerBinding {
    ApprovedPeerBinding::new_service_trusted(
        card,
        actor("worker"),
        "notify",
        "https://peer.example/a2a",
        "rest",
        ingress(),
        ApprovedServicePlan::new_trusted(vec![provider()], direct).unwrap(),
    )
    .unwrap()
}
fn registry(store: Arc<dyn StateStore>, binding: ApprovedPeerBinding) -> ApprovedPeerRegistry {
    ApprovedPeerRegistry::new_trusted(store, "city", "tenant", vec![binding]).unwrap()
}
struct Fixture {
    store: Arc<dyn StateStore>,
    coordinator: AuthorityCoordinator,
    contexts: TrustedContextStore,
    clock: ManualClock,
    parent: VerifiedExecutionContext,
    recipient: VerifiedExecutionContext,
    grant: DelegationGrant,
    binding: ApprovedPeerBinding,
    registry: ApprovedPeerRegistry,
}
impl Fixture {
    async fn new() -> Self {
        let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
        let coordinator = AuthorityCoordinator::initialize(
            store.clone(),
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
        let clock = ManualClock::new(chrono::DateTime::from_timestamp_millis(100).unwrap());
        let contexts = TrustedContextStore::new(
            store.clone(),
            coordinator.clone(),
            "city-domain".into(),
            "key".into(),
            vec![ContextSigningKey::new("key".into(), vec![7; 32]).unwrap()],
        )
        .unwrap();
        publish_actor(&coordinator, "caller", vec![ingress()]).await;
        publish_actor(&coordinator, "worker", vec![provider()]).await;
        let approved_card = card();
        let binding = binding(&approved_card, vec![provider()]);
        let grant = DelegationGrant {
            id: "service".into(),
            revision: 1,
            source: actor("caller"),
            target: actor("worker"),
            agent_resource: resource(ResourceKind::Agent, "responder"),
            binding_digest: binding.digest().into(),
            skill: "notify".into(),
            ingress_effect: ingress(),
            effects: vec![provider()],
            valid_from_ms: 0,
            limits: limits(),
            max_depth: 3,
        };
        publish_grant(&coordinator, grant.clone(), &clock).await;
        let parent = contexts
            .capture_delegating_root(DelegatingRootAdmission {
                admission_key: "caller-root",
                admission: admission(&coordinator, "caller", vec![ingress()]).await,
                permits: &permits("caller"),
                credential: credential("caller"),
                grants: vec![reference("service")],
                limits: limits(),
                representation: None,
                clock: &clock,
            })
            .await
            .unwrap();
        let recipient = contexts
            .capture_credentialed_root(
                admission(&coordinator, "worker", vec![provider()]).await,
                &permits("worker"),
                credential("worker"),
                limits(),
                &clock,
            )
            .await
            .unwrap();
        publish_registry(store.as_ref(), &live_agent(&clock), &approved_card).await;
        let registry = registry(store.clone(), binding.clone());
        Self {
            store,
            coordinator,
            contexts,
            clock,
            parent,
            recipient,
            grant,
            binding,
            registry,
        }
    }
    async fn retire(&self) {
        self.coordinator
            .revoke_delegation_grant(
                "retire",
                "service",
                1,
                &issuer(&self.grant),
                &self.coordinator.snapshot().await.unwrap().stamp(),
                "stop service",
                &self.clock,
            )
            .await
            .unwrap();
    }
    async fn discover(
        &self,
        parent: &VerifiedExecutionContext,
        resolver: &Resolver<'_>,
    ) -> Vec<acteon_executor::delegation::PeerCandidate> {
        self.registry
            .discover_candidates(
                "notify",
                PeerCandidateQuery {
                    coordinator: &self.coordinator,
                    parent,
                    parent_permits: &permits("caller"),
                    recipients: resolver,
                    clock: &self.clock,
                },
            )
            .await
            .unwrap()
    }
}
struct Resolver<'a> {
    fixture: &'a Fixture,
    calls: AtomicUsize,
    retire: bool,
    expire: bool,
}
impl<'a> Resolver<'a> {
    fn new(fixture: &'a Fixture) -> Self {
        Self {
            fixture,
            calls: AtomicUsize::new(0),
            retire: false,
            expire: false,
        }
    }
}
#[async_trait::async_trait]
impl PeerRecipientResolver for Resolver<'_> {
    async fn resolve(
        &self,
        _: &str,
        _: &str,
        target: &PrincipalIdentity,
    ) -> Result<Option<RecipientDiscoveryContext>, PeerDiscoveryError> {
        assert_eq!(target, &actor("worker"));
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.retire {
            self.fixture.retire().await;
        }
        if self.expire {
            self.fixture
                .clock
                .advance_to(std::time::Duration::from_secs(20))
                .unwrap();
        }
        Ok(Some(RecipientDiscoveryContext {
            context: self.fixture.recipient.clone(),
            permits: permits("worker"),
        }))
    }
}

struct TransportAdapter {
    digest: String,
    capability: PeerSubmissionCapability,
    outcome: AtomicU8,
    calls: AtomicUsize,
    observation_calls: AtomicUsize,
    cancellation_calls: AtomicUsize,
    continuation_calls: AtomicUsize,
    authorization_calls: AtomicUsize,
    observed: std::sync::Mutex<Option<Task>>,
}
impl TransportAdapter {
    fn new(
        binding: &ApprovedPeerBinding,
        capability: PeerSubmissionCapability,
        outcome: u8,
    ) -> Self {
        Self {
            digest: binding.digest().into(),
            capability,
            outcome: AtomicU8::new(outcome),
            calls: AtomicUsize::new(0),
            observation_calls: AtomicUsize::new(0),
            cancellation_calls: AtomicUsize::new(0),
            continuation_calls: AtomicUsize::new(0),
            authorization_calls: AtomicUsize::new(0),
            observed: std::sync::Mutex::new(None),
        }
    }
}
#[async_trait::async_trait]
impl PeerTransportAdapter for TransportAdapter {
    fn revision(&self) -> &'static str {
        "test-a2a-v1"
    }
    fn binding_digest(&self) -> &str {
        &self.digest
    }
    fn submission_capability(&self) -> PeerSubmissionCapability {
        self.capability
    }
    async fn send(
        &self,
        request: PeerSendRequest<'_>,
    ) -> Result<PeerSendDisposition, PeerTransportError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(request.endpoint, "https://peer.example/a2a");
        assert_eq!(request.transport, "rest");
        assert_eq!(request.message.message_id, "peer-message");
        if self.outcome.load(Ordering::SeqCst) == 4 {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            return Ok(PeerSendDisposition::Uncertain);
        }
        match self.outcome.load(Ordering::SeqCst) {
            0 => {
                let task = Task::new(
                    "remote-task",
                    request.parent.namespace(),
                    request.parent.tenant(),
                );
                *self.observed.lock().unwrap() = Some(task.clone());
                Ok(PeerSendDisposition::Accepted {
                    task: Box::new(task),
                    source_context: request.parent.clone(),
                    progress_cursor: Some("\"cursor-1\"".into()),
                })
            }
            1 => Ok(PeerSendDisposition::Uncertain),
            2 => Ok(PeerSendDisposition::Rejected {
                code: "peer_denied".into(),
            }),
            _ => Ok(PeerSendDisposition::Accepted {
                task: Box::new(Task::new(
                    "remote-task",
                    request.parent.namespace(),
                    "wrong-tenant",
                )),
                source_context: request.parent.clone(),
                progress_cursor: Some("\"cursor-1\"".into()),
            }),
        }
    }

    async fn observe_task(
        &self,
        request: PeerTaskRequest<'_>,
    ) -> Result<PeerTaskObservation, PeerTransportError> {
        self.observation_calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(request.endpoint, "https://peer.example/a2a");
        assert_eq!(request.transport, "rest");
        assert_eq!(request.task_id, "remote-task");
        assert_eq!(request.source_context.namespace(), "city");
        let mut task = self
            .observed
            .lock()
            .unwrap()
            .clone()
            .ok_or(PeerTransportError::Unavailable)?;
        let outcome = self.outcome.load(Ordering::SeqCst);
        if outcome == 13 {
            assert!(request.progress_cursor.is_some());
        } else if outcome == 14 {
            assert!(request.progress_cursor.is_none());
        } else if outcome == 15 {
            assert_eq!(request.progress_cursor, Some("\"cursor-1\""));
        } else if matches!(outcome, 30..=34) {
            assert_eq!(request.progress_cursor, Some("\"cursor-2\""));
        } else {
            assert_eq!(
                request.progress_cursor,
                Some(if outcome == 6 {
                    "\"cursor-2\""
                } else {
                    "\"cursor-1\""
                })
            );
        }
        if outcome == 13 {
            return Ok(PeerTaskObservation::Unchanged {
                progress_cursor: request.progress_cursor.unwrap().into(),
            });
        }
        match outcome {
            5 | 14 => task.transition_to(TaskState::Working, None).unwrap(),
            6 => task.transition_to(TaskState::Completed, None).unwrap(),
            7 => task.id = "substituted-task".into(),
            34 => task.transition_to(TaskState::Canceled, None).unwrap(),
            _ => {}
        }
        if outcome != 7 {
            *self.observed.lock().unwrap() = Some(task.clone());
        }
        Ok(PeerTaskObservation::Updated {
            task: Box::new(task),
            progress_cursor: Some(
                match outcome {
                    5 | 7 | 14 | 15 => "\"cursor-2\"",
                    6 | 30..=34 => "\"cursor-3\"",
                    _ => "\"cursor-1\"",
                }
                .into(),
            ),
        })
    }

    async fn cancel_task(
        &self,
        request: PeerTaskRequest<'_>,
    ) -> Result<PeerCancelDisposition, PeerTransportError> {
        self.cancellation_calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(request.task_id, "remote-task");
        assert_eq!(request.source_context.namespace(), "city");
        match self.outcome.load(Ordering::SeqCst) {
            8 => {
                let mut task = self.observed.lock().unwrap().clone().unwrap();
                task.transition_to(TaskState::Canceled, None).unwrap();
                *self.observed.lock().unwrap() = Some(task.clone());
                Ok(PeerCancelDisposition::Final {
                    task: Box::new(task),
                })
            }
            9 => Ok(PeerCancelDisposition::Uncertain),
            10 => Ok(PeerCancelDisposition::Unsupported),
            11 => Ok(PeerCancelDisposition::Rejected {
                code: "remote_cancel_denied".into(),
            }),
            12 => {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                Ok(PeerCancelDisposition::Uncertain)
            }
            13 => Ok(PeerCancelDisposition::Restricted {
                task: Box::new(self.observed.lock().unwrap().clone().unwrap()),
            }),
            _ => Err(PeerTransportError::Unavailable),
        }
    }

    async fn continue_task(
        &self,
        request: PeerContinuationRequest<'_>,
    ) -> Result<PeerContinuationDisposition, PeerTransportError> {
        self.continuation_calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(request.endpoint, "https://peer.example/a2a");
        assert_eq!(request.transport, "rest");
        assert_eq!(request.task_id, "remote-task");
        assert_eq!(request.challenge_id, "input-approval");
        assert_eq!(request.progress_cursor, Some("\"cursor-2\""));
        assert_eq!(request.message.task_id.as_deref(), Some("remote-task"));
        assert_eq!(
            request
                .message
                .metadata
                .get(acteon_core::TASK_CHALLENGE_ID_METADATA_KEY)
                .and_then(serde_json::Value::as_str),
            Some("input-approval")
        );
        match self.outcome.load(Ordering::SeqCst) {
            20 => {
                let mut task = self.observed.lock().unwrap().clone().unwrap();
                task.append_history(request.message.clone()).unwrap();
                task.transition_to(TaskState::Working, None).unwrap();
                *self.observed.lock().unwrap() = Some(task.clone());
                Ok(PeerContinuationDisposition::Accepted {
                    task: Box::new(task),
                    progress_cursor: "\"cursor-3\"".into(),
                })
            }
            21 => Ok(PeerContinuationDisposition::Uncertain),
            22 => Ok(PeerContinuationDisposition::Rejected {
                code: "remote_input_denied".into(),
            }),
            23 => Ok(PeerContinuationDisposition::Accepted {
                task: Box::new(self.observed.lock().unwrap().clone().unwrap()),
                progress_cursor: "\"cursor-3\"".into(),
            }),
            _ => Err(PeerTransportError::Unavailable),
        }
    }

    async fn resolve_authorization(
        &self,
        request: PeerAuthorizationRequest<'_>,
    ) -> Result<PeerAuthorizationDisposition, PeerTransportError> {
        self.authorization_calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(request.endpoint, "https://peer.example/a2a");
        assert_eq!(request.transport, "rest");
        assert_eq!(request.task_id, "remote-task");
        assert_eq!(request.challenge_id, "authorization-approval");
        assert_eq!(request.progress_cursor, Some("\"cursor-2\""));
        match self.outcome.load(Ordering::SeqCst) {
            30 => {
                let mut task = self.observed.lock().unwrap().clone().unwrap();
                task.transition_to(TaskState::Working, None).unwrap();
                *self.observed.lock().unwrap() = Some(task.clone());
                Ok(PeerAuthorizationDisposition::Resolved {
                    task: Box::new(task),
                    progress_cursor: "\"cursor-3\"".into(),
                })
            }
            31 => {
                let mut task = self.observed.lock().unwrap().clone().unwrap();
                task.transition_to(TaskState::Working, None).unwrap();
                *self.observed.lock().unwrap() = Some(task);
                Ok(PeerAuthorizationDisposition::Uncertain)
            }
            32 => Ok(PeerAuthorizationDisposition::Rejected {
                code: "authorization_revoked".into(),
            }),
            33 => Ok(PeerAuthorizationDisposition::Resolved {
                task: Box::new(self.observed.lock().unwrap().clone().unwrap()),
                progress_cursor: "\"cursor-3\"".into(),
            }),
            34 => Ok(PeerAuthorizationDisposition::Uncertain),
            _ => Err(PeerTransportError::Unavailable),
        }
    }
}

fn peer_message(text: &str) -> TaskMessage {
    TaskMessage::text("peer-message", TaskRole::User, text)
}

fn peer_transport(f: &Fixture, adapter: Arc<dyn PeerTransportAdapter>) -> DurablePeerTransport {
    DurablePeerTransport::new_trusted(
        PeerTransportDependencies {
            state: f.store.clone(),
            coordinator: f.coordinator.clone(),
            clock: Arc::new(f.clock.clone()),
            encryptor: None,
        },
        adapter,
        std::time::Duration::from_secs(1),
    )
    .unwrap()
}

async fn refresh_peer(
    f: &Fixture,
    transport: &DurablePeerTransport,
    submission_id: uuid::Uuid,
) -> acteon_executor::delegation::PeerSendReceipt {
    transport
        .refresh_task(
            &f.registry,
            "responder",
            "notify",
            &f.parent,
            &permits("caller"),
            submission_id,
        )
        .await
        .unwrap()
}

async fn pause_remote_for_input(
    f: &Fixture,
    transport: &DurablePeerTransport,
    adapter: &TransportAdapter,
    submission_id: uuid::Uuid,
) {
    {
        let mut task = adapter.observed.lock().unwrap().clone().unwrap();
        task.transition_to(TaskState::Working, None).unwrap();
        task.set_pending_approval("input-approval");
        task.transition_to(TaskState::InputRequired, None).unwrap();
        *adapter.observed.lock().unwrap() = Some(task);
    }
    adapter.outcome.store(15, Ordering::SeqCst);
    let refreshed = refresh_peer(f, transport, submission_id).await;
    assert!(matches!(
        refreshed.status,
        PeerSendStatus::Accepted { task, .. }
            if task.status.state == TaskState::InputRequired
                && task.pending_approval_id.as_deref() == Some("input-approval")
    ));
}

async fn pause_remote_for_authorization(
    f: &Fixture,
    transport: &DurablePeerTransport,
    adapter: &TransportAdapter,
    submission_id: uuid::Uuid,
) {
    {
        let mut task = adapter.observed.lock().unwrap().clone().unwrap();
        task.transition_to(TaskState::Working, None).unwrap();
        task.set_pending_approval("authorization-approval");
        task.transition_to(TaskState::AuthRequired, None).unwrap();
        *adapter.observed.lock().unwrap() = Some(task);
    }
    adapter.outcome.store(15, Ordering::SeqCst);
    let refreshed = refresh_peer(f, transport, submission_id).await;
    assert!(matches!(
        refreshed.status,
        PeerSendStatus::Accepted { task, .. }
            if task.status.state == TaskState::AuthRequired
                && task.pending_approval_id.as_deref() == Some("authorization-approval")
    ));
}

async fn corrupt_continuation_prior_task(f: &Fixture, continuation_id: uuid::Uuid) {
    let key = StateKey::new(
        "city",
        "tenant",
        KeyKind::Custom(acteon_executor::delegation::transport::PEER_CONTINUATION_KIND.into()),
        continuation_id.to_string(),
    );
    let mut value: serde_json::Value =
        serde_json::from_str(&f.store.get(&key).await.unwrap().unwrap()).unwrap();
    value["prior_task"]["id"] = serde_json::json!("substituted-task");
    f.store
        .set(&key, &serde_json::to_string(&value).unwrap(), None)
        .await
        .unwrap();
}

mod discovery_and_qualification;
mod peer_authorization_and_continuation;
mod submission_refresh_and_cancel;
