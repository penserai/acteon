//! Original middleware proof, current scope policy, and management CAS together.
fn http_input(value: impl serde::Serialize) -> serde_json::Value {
    let mut value = serde_json::to_value(value).unwrap();
    fn strip(value: &mut serde_json::Value) {
        if let Some(object) = value.as_object_mut() {
            object.remove("namespace");
            object.remove("tenant");
            object.remove("scope");
        } else if let Some(items) = value.as_array_mut() {
            for item in items {
                strip(item);
            }
        }
    }
    strip(&mut value);
    value
}

use acteon_governance::{AuthorityCoordinator, CoordinatorLimits};
use acteon_server::{
    auth::{
        AuthProvider, authority::AuthAuthority, config::AuthFileConfig, crypto::SecretString,
        middleware::AuthLayer, projection::AuthenticatedExecutionConfiguration,
    },
    config::{AuthAuthorityConfig, ExecutionAuthorityConfig, ProviderConfig},
    execution_authority::{
        ExecutionAuthorityRuntime, ExecutionProviderRegistry, ExecutionRuntimeDependencies,
        FederationImportAdmission, ManagementError,
    },
    provider_factory::StaticWebhook,
};
use acteon_state::StateStore;
use acteon_state_memory::MemoryStateStore;
use axum::{Extension, Router, body::Body, http::Request, routing::get};
use serde_json::json;
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

fn config() -> ExecutionAuthorityConfig {
    serde_json::from_value(json!({"scopes":[{
        "namespace":"prod", "tenant":"acme", "bootstrap":true,
        "publisher":{"id":"publisher","kind":"system"},
        "subjects":[{"id":"operator","kind":"human"},{"id":"agent/maya","kind":"agent"}],
        "routes":[{"provider":"incident","action_type":"execute"}],
        "valid_from_ms":0, "credential_limits":{"max_units":5,"max_concurrent":2,"deadline_ms":4_102_444_800_000_i64},
        "root_max_units":5, "root_max_concurrent":1, "root_lifetime_ms":60000,
        "managers":[{"principal":{"id":"operator","kind":"human"},"subjects":[{"id":"agent/maya","kind":"agent"}],
            "routes":[{"provider":"incident","action_type":"execute"}],"valid_from_ms":0,
            "limits":{"max_units":5,"max_concurrent":2,"deadline_ms":4_102_444_800_000_i64},
            "can_issue_permits":true,"can_intervene":true}]
    }]})).unwrap()
}
fn auth() -> AuthFileConfig {
    toml::from_str(&format!(
        r#"
authority_revision = 1
[settings]
jwt_secret = {:?}
[[api_keys]]
scope = {{ namespace = "prod", tenant = "acme" }}
name = "operator"
authority_id = "credential/operator"
principal = {{id="operator",kind="human"}}
key_hash = {:?}
role = "operator"
[[api_keys.grants]]
namespaces = ["prod"]
tenants = ["acme"]
providers = ["audit"]
actions = ["read"]
"#,
        "t".repeat(32),
        acteon_server::auth::api_key::hash_api_key("operator-secret")
    ))
    .unwrap()
}
fn registry() -> ExecutionProviderRegistry {
    registry_and_provider().0
}
fn registry_and_provider() -> (
    ExecutionProviderRegistry,
    Arc<dyn acteon_provider::DynProvider>,
) {
    let config: ProviderConfig =
        toml::from_str("name='incident'\ntype='webhook'\nurl='https://example.com/incident'\n")
            .unwrap();
    let factory = StaticWebhook::build(&config, None).unwrap();
    let mut registry = ExecutionProviderRegistry::default();
    let actual = factory.provider();
    registry.register(actual.clone(), Some(factory)).unwrap();
    (registry, actual)
}
async fn runtime(
    registry: &ExecutionProviderRegistry,
    config: &ExecutionAuthorityConfig,
    state: Arc<dyn StateStore>,
) -> ExecutionAuthorityRuntime {
    runtime_with_clock(
        registry,
        config,
        state,
        Arc::new(acteon_time::SystemClock::default()),
    )
    .await
}
async fn runtime_with_clock(
    registry: &ExecutionProviderRegistry,
    config: &ExecutionAuthorityConfig,
    state: Arc<dyn StateStore>,
    clock: Arc<dyn acteon_time::Clock>,
) -> ExecutionAuthorityRuntime {
    let scopes = registry
        .prepare(config, ("auth-control", "deployment"), &[8; 32])
        .unwrap();
    ExecutionAuthorityRuntime::install(
        registry,
        scopes,
        ExecutionRuntimeDependencies {
            state,
            executor: acteon_executor::ExecutorConfig::default(),
            clock,
            stream_tx: None,
            audit: None,
            encryptor: None,
            outbound_tls: None,
            signing_key: vec![9; 32].into(),
        },
    )
    .await
    .unwrap()
}
async fn authority(state: Arc<dyn StateStore>) -> Arc<AuthAuthority> {
    let coordinator = AuthorityCoordinator::initialize(
        state,
        "auth-control",
        "deployment",
        CoordinatorLimits::default(),
    )
    .await
    .unwrap();
    Arc::new(
        AuthAuthority::new(
            coordinator,
            &AuthAuthorityConfig {
                namespace: "auth-control".into(),
                tenant: "deployment".into(),
                source_id: "auth".into(),
                bootstrap: true,
            },
            SecretString::new("shared-auth-key-at-least-32-bytes".into()),
        )
        .unwrap(),
    )
}
async fn proof(auth: Arc<AuthProvider>) -> AuthenticatedExecutionConfiguration {
    proof_with_secret(auth, "operator-secret").await
}
async fn proof_with_secret(
    auth: Arc<AuthProvider>,
    secret: &str,
) -> AuthenticatedExecutionConfiguration {
    let saved = Arc::new(Mutex::new(None));
    let captured = saved.clone();
    let router = Router::new()
        .route(
            "/proof",
            get(
                move |Extension(proof): Extension<AuthenticatedExecutionConfiguration>| {
                    let captured = captured.clone();
                    async move {
                        *captured.lock().unwrap() = Some(proof);
                    }
                },
            ),
        )
        .layer(AuthLayer::new(Some(auth)));
    let response = router
        .oneshot(
            Request::builder()
                .uri("/proof")
                .header("authorization", format!("Bearer {secret}"))
                .header("x-acteon-principal", "forged-admin")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    saved.lock().unwrap().take().unwrap()
}

fn federation_auth() -> AuthFileConfig {
    toml::from_str(&format!(
        r#"
authority_revision = 1
[settings]
jwt_secret = {:?}
[[api_keys]]
scope = {{ namespace = "prod", tenant = "acme" }}
name = "operator"
authority_id = "credential/operator"
principal = {{id="operator",kind="human"}}
key_hash = {:?}
role = "operator"
[[api_keys.grants]]
namespaces = ["prod"]
tenants = ["acme"]
providers = ["audit"]
actions = ["read"]
[[api_keys]]
scope = {{ namespace = "prod", tenant = "acme" }}
name = "remote-peer"
authority_id = "credential/remote-peer"
principal = {{id="agent/remote-peer",kind="agent"}}
key_hash = {:?}
role = "executor"
[[api_keys.grants]]
namespaces = ["prod"]
tenants = ["acme"]
providers = ["incident"]
actions = ["execute"]
"#,
        "t".repeat(32),
        acteon_server::auth::api_key::hash_api_key("operator-secret"),
        acteon_server::auth::api_key::hash_api_key("remote-secret"),
    ))
    .unwrap()
}

fn federation_config(
    registry: &ExecutionProviderRegistry,
) -> (
    ExecutionAuthorityConfig,
    acteon_governance::federation::FederationEnvelopeSigner,
) {
    use acteon_core::{PrincipalIdentity, PrincipalKind};
    use acteon_governance::federation::{
        FederationEnvelopeSigner, FederationGrantCeiling, FederationTrust,
    };
    let mut configuration = config();
    let scope = &mut configuration.scopes[0];
    let source = PrincipalIdentity::new("agent/remote-peer", PrincipalKind::Agent).unwrap();
    let target = PrincipalIdentity::new("agent/notifier", PrincipalKind::Agent).unwrap();
    scope.subjects.extend([source.clone(), target.clone()]);
    let mut card = acteon_core::AgentCard::new("notifier", "prod", "acme", "Notifier", "1");
    card.skills.push(acteon_core::Skill::new("notify"));
    card.interfaces.push(acteon_core::AgentCardInterface {
        kind: "rest".into(),
        url: "https://agents.example/notifier".into(),
    });
    scope.agent_services = serde_json::from_value(json!([{
        "card":card,"principal":target,"skill":"notify","endpoint":"https://agents.example/notifier",
        "endpoint_id":"notifier-api","route":scope.routes[0],"recipient_key_env":"ACTEON_TEST_AGENT_RECIPIENT",
        "recipient_permits":[{"id":"worker-provider","accepted_revision":1}],
        "grants":[{"id":"remote-notifier","revision":1,"source":source,
            "source_permits":[{"id":"remote-service","accepted_revision":1}],
            "valid_from_ms":0,"limits":scope.credential_limits,"max_depth":4}]
    }]))
    .unwrap();
    scope.permits = serde_json::from_value(json!([
        {"id":"remote-service","revision":1,"subject":source,"routes":[],"agents":["notifier"],"valid_from_ms":0,"limits":scope.credential_limits},
        {"id":"worker-provider","revision":1,"subject":target,"routes":scope.routes,"valid_from_ms":0,"limits":scope.credential_limits}
    ]))
    .unwrap();
    let limits = scope.credential_limits.clone();
    let _ = scope;
    let prepared = registry
        .prepare(&configuration, ("auth-control", "deployment"), &[8; 32])
        .unwrap();
    let binding_digest = prepared[0]
        .agent_service_binding_digest("notifier")
        .unwrap()
        .to_owned();
    let agent_resource = prepared[0]
        .agent_service_ingress_effect("notifier")
        .unwrap()
        .resources
        .iter()
        .find(|resource| resource.kind() == acteon_core::ResourceKind::Agent)
        .unwrap()
        .clone();
    let ingress_effect = prepared[0]
        .agent_service_ingress_effect("notifier")
        .unwrap()
        .clone();
    let effects = prepared[0]
        .agent_service_direct_effects("notifier")
        .unwrap()
        .to_vec();
    let signer = FederationEnvelopeSigner::from_secret([7; 32]);
    let trust = FederationTrust {
        id: "remote-prod".into(),
        revision: 1,
        foreign_domain: "remote.example".into(),
        local_audience: "local.example".into(),
        key_id: "remote-key-v1".into(),
        verifying_key: signer.verifying_key_hex(),
        minimum_issuer_epoch: 1,
        max_revocation_staleness_ms: 60_000,
        max_clock_skew_ms: 1_000,
        valid_from_ms: 0,
        deadline_ms: limits.deadline_ms,
        approved: vec![FederationGrantCeiling {
            source: source.clone(),
            target: target.clone(),
            agent_resource,
            binding_digest,
            skill: "notify".into(),
            ingress_effect,
            effects,
            limits,
            max_depth: 2,
        }],
    };
    let scope = &mut configuration.scopes[0];
    scope.federation = Some(acteon_server::config::ExecutionFederationConfig {
        local_audience: "local.example".into(),
        capability_publisher: None,
        trusts: vec![trust],
        peers: vec![acteon_server::config::FederationPeerConfig {
            foreign_domain: "remote.example".into(),
            authentication_principal: source,
            trust_ids: vec!["remote-prod".into()],
        }],
        exports: vec![],
    });
    scope.managers[0].can_manage_federation = true;
    scope.managers[0].federation_trust_ids = vec!["remote-prod".into()];
    (configuration, signer)
}
fn revoke() -> acteon_core::GovernanceInterventionRequest {
    serde_json::from_value(
        json!({"namespace":"prod","tenant":"acme","change_id":"stale-request","reason":"reviewed",
        "change":{"kind":"revoke_subject","subject":{"id":"agent/maya","kind":"agent"}}}),
    )
    .unwrap()
}

fn workforce_config() -> ExecutionAuthorityConfig {
    let mut declaration = config();
    declaration.scopes[0].managers[0].workforce =
        Some(acteon_server::config::WorkforceManagerConfig {
            teams: vec![acteon_core::TeamRef::new("prod", "acme", "reliability").unwrap()],
            job_classes: vec!["execute".into()],
            can_manage_roster: true,
            can_issue_mandates: true,
        });
    declaration
}
fn team_change(id: &str) -> acteon_core::workforce::WorkforceChangeRequest {
    serde_json::from_value(json!({"namespace":"prod","tenant":"acme","change_id":id,"reason":"reviewed",
        "change":{"kind":"put_team","team":{"team":{"domain":"prod","tenant":"acme","id":"reliability"},"revision":1,"name":"Reliability"}}})).unwrap()
}

fn history_router(
    state: Arc<dyn StateStore>,
    runtime: Arc<ExecutionAuthorityRuntime>,
    auth: Arc<AuthProvider>,
) -> Router {
    history_router_with_runtime(state, Some(runtime), auth, false)
}
fn history_router_with_runtime(
    state: Arc<dyn StateStore>,
    runtime: Option<Arc<ExecutionAuthorityRuntime>>,
    auth: Arc<AuthProvider>,
    bus_enabled: bool,
) -> Router {
    #[cfg(not(feature = "bus"))]
    let _ = bus_enabled;
    let gateway = acteon_gateway::GatewayBuilder::new()
        .state(state)
        .lock(Arc::new(acteon_state_memory::MemoryDistributedLock::new()))
        .build()
        .unwrap();
    let metrics = gateway.metrics_arc();
    acteon_server::api::router(acteon_server::api::AppState {
        timeline: None,
        gateway: Arc::new(gateway),
        metrics,
        audit: None,
        analytics: None,
        auth: Some(auth),
        execution_authority: runtime,
        rate_limiter: None,
        embedding: None,
        embedding_metrics: None,
        connection_registry: None,
        a2a_discovery_cache: Arc::new(
            acteon_server::api::a2a_discovery_cache::DiscoveryCache::new(),
        ),
        dispatch_semaphore: Arc::new(tokio::sync::Semaphore::new(1000)),
        config: acteon_server::config::ConfigSnapshot::default(),
        static_quotas: None,
        static_templates: None,
        ui_path: None,
        ui_enabled: false,
        cors_allowed_origins: Vec::new(),
        signature_verifier: None,
        replay_protection: None,
        #[cfg(feature = "swarm")]
        swarm_registry: None,
        #[cfg(feature = "bus")]
        bus_backend: if bus_enabled {
            Some(acteon_bus::MemoryBackend::new())
        } else {
            None
        },
        #[cfg(feature = "bus")]
        bus_schema_validator: acteon_bus::SchemaValidator::new(),
        #[cfg(feature = "bus")]
        bus_sessions: Arc::new(acteon_server::bus_sessions::BusSessionRegistry::default()),
    })
}

async fn projected_auth_provider(
    tables: &AuthFileConfig,
    state: Arc<dyn StateStore>,
    authority: Arc<AuthAuthority>,
    runtime: &ExecutionAuthorityRuntime,
) -> Arc<AuthProvider> {
    Arc::new(
        AuthProvider::new_with_scope_projection(tables, state, authority, runtime.projectors())
            .await
            .unwrap(),
    )
}

fn history_archive_config() -> ExecutionAuthorityConfig {
    let registry = registry();
    let mut archive = config();
    let prepared = registry
        .prepare(&archive, ("auth-control", "deployment"), &[8; 32])
        .unwrap();
    let scope = &mut archive.scopes[0];
    scope.historical_effects = prepared[0]
        .catalog()
        .definitions("prod", "acme")
        .into_iter()
        .map(|d| d.effect)
        .collect();
    scope.bootstrap = false;
    scope.history_only = true;
    scope.routes.clear();
    let manager = &mut scope.managers[0];
    manager.routes.clear();
    manager.can_issue_permits = false;
    manager.can_intervene = false;
    manager.can_read_history = true;
    archive
}

struct HistoryReadFixture {
    faults: Arc<acteon_state::testing::faults::FaultStore>,
    state: Arc<dyn StateStore>,
    runtime: Arc<ExecutionAuthorityRuntime>,
    provider: Arc<AuthProvider>,
    authority: Arc<AuthAuthority>,
    tables: AuthFileConfig,
    clock: Arc<acteon_time::ManualClock>,
    execution_id: uuid::Uuid,
    proof: AuthenticatedExecutionConfiguration,
}

// Explicit production authentication, capture, and persistence setup for ordered races.
async fn history_read_fixture() -> HistoryReadFixture {
    history_read_fixture_with_reconciliation(false).await
}

async fn history_read_fixture_with_reconciliation(reconciliation: bool) -> HistoryReadFixture {
    history_read_fixture_with_verifier(reconciliation, false).await
}

#[allow(clippy::too_many_lines)]
async fn history_read_fixture_with_verifier(
    reconciliation: bool,
    install_verifier: bool,
) -> HistoryReadFixture {
    use acteon_executor::governed::GovernedProviderExecutor;
    use acteon_governance::{
        context::{ContextSigningKey, ExecutionContextHandle, TrustedContextStore},
        permit::PermitReference,
    };
    use acteon_state::testing::faults::{FaultStore, FaultTiming, WriteOperation};
    let faults = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
    let state: Arc<dyn StateStore> = faults.clone();
    let (registry, actual) = registry_and_provider();
    let clock = Arc::new(acteon_time::ManualClock::new(chrono::Utc::now()));
    let mut configuration = config();
    let scope = &mut configuration.scopes[0];
    let operator = scope.managers[0].principal.clone();
    scope.managers[0].subjects = vec![operator.clone()];
    scope.managers[0].can_read_history = true;
    scope.managers[0].limits.deadline_ms =
        acteon_time::Clock::now(clock.as_ref()).timestamp_millis() + 60_000;
    scope.permits = vec![
        serde_json::from_value(json!({
            "id":"operator-incident", "revision":1, "subject":operator,
            "routes":[{"provider":"incident","action_type":"execute"}], "valid_from_ms":0,
            "limits":{"max_units":5,"max_concurrent":1,"deadline_ms":4_102_444_800_000_i64}
        }))
        .unwrap(),
    ];
    let prepared = registry
        .prepare(&configuration, ("auth-control", "deployment"), &[8; 32])
        .unwrap();
    if reconciliation {
        let manager = &mut configuration.scopes[0].managers[0];
        manager.can_reconcile = true;
        manager.reconciliation_resources = prepared[0]
            .catalog()
            .definitions("prod", "acme")
            .into_iter()
            .flat_map(|d| d.effect.resources)
            .collect();
    }
    let prepared = registry
        .prepare(&configuration, ("auth-control", "deployment"), &[8; 32])
        .unwrap();
    let mut runtime =
        runtime_with_clock(&registry, &configuration, state.clone(), clock.clone()).await;
    if install_verifier {
        let action = acteon_core::Action::new("prod", "acme", "incident", "execute", json!({}));
        let digest = prepared[0]
            .catalog()
            .resolve(&action, &actual)
            .unwrap()
            .reconciliation_binding_digest()
            .unwrap();
        let source = serde_json::from_value(json!({
            "namespace":"prod", "tenant":"acme", "binding_digest":digest,
            "source_id":"test-finality-source", "qualification_ref":"test/external-finality-contract",
            "verifier_revision":"qualified-source-v1",
            "keys":[{"id":"dedicated-key", "secret_env":"ACTEON_FINALITY_TEST_KEY"}]
        })).unwrap();
        let installations = acteon_server::config::prepare_reconciliation_sources(
            &[source],
            Some(&configuration),
            |name| {
                (name == "ACTEON_FINALITY_TEST_KEY")
                    .then(|| zeroize::Zeroizing::new(hex::encode([47; 32])))
            },
        )
        .unwrap();
        runtime = runtime
            .with_trusted_reconciliation_verifiers(installations)
            .unwrap();
    }
    let runtime = Arc::new(runtime);
    let authority = authority(state.clone()).await;
    let mut tables = auth();
    tables.api_keys[0].grants[0].providers = vec!["incident".into()];
    tables.api_keys[0].grants[0].actions = vec!["execute".into()];
    let provider =
        projected_auth_provider(&tables, state.clone(), authority.clone(), &runtime).await;
    runtime.publish_deployment_permits(None).await.unwrap();
    let proof = proof(provider.clone()).await;
    let binding = proof.scope("prod", "acme").unwrap();
    let coordinator = AuthorityCoordinator::connect(state.clone(), "prod", "acme")
        .await
        .unwrap();
    let contexts = Arc::new(
        TrustedContextStore::new(
            state.clone(),
            coordinator.clone(),
            "acteon.server.execution.v1".into(),
            "deployment-v1".into(),
            vec![ContextSigningKey::new("deployment-v1".into(), vec![9; 32]).unwrap()],
        )
        .unwrap(),
    );
    let action = acteon_core::Action::new(
        "prod",
        "acme",
        "incident",
        "execute",
        json!({"incident":42}),
    );
    let execution_id = uuid::Uuid::new_v4();
    let permits = vec![PermitReference {
        id: "operator-incident".into(),
        accepted_revision: 1,
    }];
    let context = prepared[0]
        .capture_root(
            acteon_server::execution_authority::RootExecutionRequest {
                admission_key: "history-read-race",
                handle: ExecutionContextHandle::new(),
                execution_id,
                action: &action,
                selected: &actual,
                authentication: &binding,
                permits: &permits,
            },
            &coordinator,
            &contexts,
            clock.as_ref(),
        )
        .await
        .unwrap();
    let driver = GovernedProviderExecutor::new(
        state.clone(),
        coordinator.clone(),
        contexts,
        prepared[0]
            .catalog()
            .resolve(&action, &actual)
            .unwrap()
            .clone(),
        acteon_executor::ExecutorConfig::default(),
        clock.clone(),
        None,
    )
    .unwrap()
    .require_credential_authority();
    faults
        .fail_next(
            acteon_state::KeyKind::Custom(acteon_governance::COORDINATOR_KIND.into()),
            WriteOperation::CompareAndSwap,
            FaultTiming::Before,
        )
        .unwrap();
    assert!(
        driver
            .execute(&context.reference().unwrap(), &permits, &action, &operator)
            .await
            .is_err()
    );
    assert_eq!(faults.consumed(), 1);
    assert!(coordinator.snapshot().await.unwrap().starts.is_empty());
    assert!(
        runtime
            .inspect_provider_history("prod", "acme", execution_id, &proof)
            .await
            .is_ok()
    );
    HistoryReadFixture {
        faults,
        state,
        runtime,
        provider,
        authority,
        tables,
        clock,
        execution_id,
        proof,
    }
}

#[derive(Debug, Clone, Copy)]
enum HistoryReadRace {
    Unchanged,
    RoleOffboarding,
    CredentialRevocation,
    SubjectRevocation,
    AuthenticationSourceDisable,
    AuthenticationEpochRotation,
    AuthenticationSourceUnavailable,
    UnavailableSourceWithExpiry,
    ManagementExpiry,
    CorruptionWithExpiry,
    ResourceClosure,
}
impl HistoryReadFixture {
    async fn assert_read_response(
        &self,
        race: HistoryReadRace,
        status: axum::http::StatusCode,
        value: &serde_json::Value,
    ) {
        if matches!(race, HistoryReadRace::Unchanged) {
            assert_eq!(status, 200);
            assert_eq!(value["subject"]["id"], "operator");
            assert_eq!(
                value["receipt"]["execution_id"],
                self.execution_id.to_string()
            );
        } else {
            if matches!(
                race,
                HistoryReadRace::CorruptionWithExpiry
                    | HistoryReadRace::UnavailableSourceWithExpiry
            ) {
                assert_eq!(
                    status, 403,
                    "expired reader learned storage integrity: {value}"
                );
            }
            if matches!(race, HistoryReadRace::AuthenticationSourceUnavailable) {
                assert_eq!(
                    status, 503,
                    "missing source was treated as caller input: {value}"
                );
                let key = acteon_state::StateKey::new(
                    "auth-control",
                    "deployment",
                    acteon_state::KeyKind::Custom(acteon_governance::COORDINATOR_KIND.into()),
                    "authority",
                );
                assert!(
                    self.state.get(&key).await.unwrap().is_none(),
                    "read recreated missing authority"
                );
            } else {
                assert!(status == 403 || status == 409, "{race:?}: {status} {value}");
            }
            assert!(value.get("receipt").is_none(), "{race:?} exposed evidence");
            assert!(
                value.get("subject").is_none(),
                "{race:?} exposed participant"
            );
        }
    }
    async fn change_during_read(&mut self, race: HistoryReadRace) {
        let change = match race {
            HistoryReadRace::Unchanged => return,
            HistoryReadRace::RoleOffboarding => {
                self.tables.authority_revision = Some(2);
                self.tables.api_keys[0].role = "viewer".into();
                self.provider.reload(&self.tables).await.unwrap();
                return;
            }
            HistoryReadRace::AuthenticationEpochRotation => {
                self.tables.authority_revision = Some(2);
                self.tables.api_keys[0].role = "viewer".into();
                // Publish from an independent auth-only host. The target scope's
                // execution projection remains unchanged, so it cannot mask this check.
                AuthProvider::new_with_authority(
                    &self.tables,
                    self.state.clone(),
                    self.authority.clone(),
                )
                .await
                .unwrap();
                return;
            }
            HistoryReadRace::AuthenticationSourceDisable => {
                let source =
                    AuthorityCoordinator::connect(self.state.clone(), "auth-control", "deployment")
                        .await
                        .unwrap();
                source
                    .change(
                        "disable-reader-at-source",
                        acteon_governance::AuthorityChange::RevokeSubject {
                            subject: "operator".into(),
                        },
                        "trusted-auth-controller",
                        "ordered offboarding",
                    )
                    .await
                    .unwrap();
                return;
            }
            HistoryReadRace::AuthenticationSourceUnavailable
            | HistoryReadRace::UnavailableSourceWithExpiry => {
                let key = acteon_state::StateKey::new(
                    "auth-control",
                    "deployment",
                    acteon_state::KeyKind::Custom(acteon_governance::COORDINATOR_KIND.into()),
                    "authority",
                );
                assert!(self.state.delete(&key).await.unwrap());
                if matches!(race, HistoryReadRace::UnavailableSourceWithExpiry) {
                    self.clock
                        .advance_to(std::time::Duration::from_secs(60))
                        .unwrap();
                }
                return;
            }
            HistoryReadRace::ManagementExpiry => {
                self.clock
                    .advance_to(std::time::Duration::from_secs(60))
                    .unwrap();
                return;
            }
            HistoryReadRace::CorruptionWithExpiry => {
                let key = acteon_state::StateKey::new(
                    "prod",
                    "acme",
                    acteon_state::KeyKind::Custom(acteon_executor::governed::OPERATION_KIND.into()),
                    self.execution_id.to_string(),
                );
                self.state
                    .set(&key, "corrupted receipt", None)
                    .await
                    .unwrap();
                self.clock
                    .advance_to(std::time::Duration::from_secs(60))
                    .unwrap();
                return;
            }
            HistoryReadRace::CredentialRevocation => json!({"kind":"revoke_credential",
                "credential_id":"credential/operator", "expected_revision":1}),
            HistoryReadRace::SubjectRevocation => json!({"kind":"revoke_subject",
                "subject":{"id":"operator", "kind":"human"}}),
            HistoryReadRace::ResourceClosure => {
                let scope = self
                    .runtime
                    .inspect_governance("prod", "acme", &self.proof)
                    .await
                    .unwrap();
                json!({"kind":"close_resource", "resource":scope.routes[0].effect.resources[0]})
            }
        };
        let request = serde_json::from_value(json!({"namespace":"prod", "tenant":"acme",
            "change_id":"history-read-race", "reason":"ordered authorization test", "change":change})).unwrap();
        self.runtime
            .intervene_governance(request, &self.proof)
            .await
            .unwrap();
    }
}

fn installed_finality_verifier()
-> Arc<dyn acteon_executor::governed::reconciliation::ProviderReconciliationVerifier> {
    Arc::new(
        acteon_executor::governed::reconciliation::HmacFinalityVerifier::new_trusted(
            "qualified-source-v1",
            std::collections::BTreeMap::from([("dedicated-key".into(), vec![47; 32])]),
        )
        .unwrap(),
    )
}

async fn register_abandoned_reconciliation_attempt(f: &HistoryReadFixture) {
    use acteon_governance::{
        AttemptEvidenceReference,
        context::{ContextSigningKey, TrustedContextStore},
        permit::{PermitReference, PermittedAttempt},
    };
    use sha2::Digest;
    let coordinator = AuthorityCoordinator::connect(f.state.clone(), "prod", "acme")
        .await
        .unwrap();
    let key = acteon_state::StateKey::new(
        "prod",
        "acme",
        acteon_state::KeyKind::Custom(acteon_executor::governed::OPERATION_KIND.into()),
        f.execution_id.to_string(),
    );
    let raw = f.state.get(&key).await.unwrap().unwrap();
    let op: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let reference: acteon_core::ExecutionContextReference =
        serde_json::from_value(op["context"].clone()).unwrap();
    let contexts = TrustedContextStore::new(
        f.state.clone(),
        coordinator.clone(),
        "acteon.server.execution.v1".into(),
        "deployment-v1".into(),
        vec![ContextSigningKey::new("deployment-v1".into(), vec![9; 32]).unwrap()],
    )
    .unwrap();
    let context = contexts
        .recover_reference_for_observation(&reference)
        .await
        .unwrap();
    let permits: Vec<PermitReference> = serde_json::from_value(op["permits"].clone()).unwrap();
    let effect = serde_json::from_value(op["binding"]["effect"].clone()).unwrap();
    let id = uuid::Uuid::new_v5(&f.execution_id, &0_u32.to_be_bytes()).to_string();
    coordinator
        .register_permitted_attempt_with_operation(
            PermittedAttempt {
                id: &id,
                context: &context,
                permits: &permits,
                effect: &effect,
                request_digest: reference.request_digest(),
                units: 1,
                clock: f.clock.as_ref(),
            },
            &AttemptEvidenceReference {
                id: f.execution_id.to_string(),
                digest: format!("{:x}", sha2::Sha256::digest(raw.as_bytes())),
            },
        )
        .await
        .unwrap();
}
fn reconciliation_url(execution_id: uuid::Uuid, tail: &str) -> String {
    format!("/v1/governance/executions/{execution_id}/attempts/0/{tail}")
}
async fn reconciliation_http(
    app: Router,
    execution_id: uuid::Uuid,
    evidence: Option<&[u8]>,
) -> axum::response::Response {
    use base64::Engine;
    let mut request = Request::builder()
        .uri(reconciliation_url(
            execution_id,
            if evidence.is_some() {
                "reconciliation"
            } else {
                "correlation"
            },
        ))
        .header("authorization", "Bearer operator-secret");
    let body = if let Some(proof) = evidence {
        request = request
            .method("POST")
            .header("content-type", "application/json");
        Body::from(
            serde_json::to_vec(&http_input(&acteon_core::ProviderReconciliationRequest {
                proof_base64: base64::engine::general_purpose::STANDARD.encode(proof),
            }))
            .unwrap(),
        )
    } else {
        Body::empty()
    };
    app.oneshot(request.body(body).unwrap()).await.unwrap()
}
async fn response_json(response: axum::response::Response) -> serde_json::Value {
    serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), 100_000)
            .await
            .unwrap(),
    )
    .unwrap()
}

fn reconciliation_archive_config() -> ExecutionAuthorityConfig {
    let mut archive = history_archive_config();
    let scope = &mut archive.scopes[0];
    scope.history_only = false;
    scope.reconciliation_only = true;
    let manager = &mut scope.managers[0];
    manager.can_reconcile = true;
    manager.reconciliation_resources = scope
        .historical_effects
        .iter()
        .flat_map(|effect| effect.resources.iter().cloned())
        .collect();
    archive
}

async fn deploy_reconciliation_archive(
    f: &mut HistoryReadFixture,
    digest: String,
    can_read_history: bool,
) {
    let mut archive = reconciliation_archive_config();
    let manager = &mut archive.scopes[0].managers[0];
    manager.subjects = vec![manager.principal.clone()];
    manager.can_read_history = can_read_history;
    let empty = ExecutionProviderRegistry::default();
    let retained = runtime_with_clock(&empty, &archive, f.state.clone(), f.clock.clone()).await;
    let source = serde_json::from_value(json!({
        "namespace":"prod","tenant":"acme","binding_digest":digest,
        "source_id":"retired-incident-journal","qualification_ref":"test/irrevocable-finality",
        "verifier_revision":"qualified-source-v1",
        "keys":[{"id":"dedicated-key","secret_env":"ACTEON_FINALITY_TEST_KEY"}]
    }))
    .unwrap();
    let installations =
        acteon_server::config::prepare_reconciliation_sources(&[source], Some(&archive), |name| {
            (name == "ACTEON_FINALITY_TEST_KEY")
                .then(|| zeroize::Zeroizing::new(hex::encode([47; 32])))
        })
        .unwrap();
    f.runtime = Arc::new(
        retained
            .with_trusted_reconciliation_verifiers(installations)
            .unwrap(),
    );
    f.tables.authority_revision = Some(2);
    f.provider =
        projected_auth_provider(&f.tables, f.state.clone(), f.authority.clone(), &f.runtime).await;
    f.proof = proof(f.provider.clone()).await;
}

async fn assert_archive_denies_live_management(f: &HistoryReadFixture) {
    let coordinator = AuthorityCoordinator::connect(f.state.clone(), "prod", "acme")
        .await
        .unwrap();
    let snapshot = coordinator.snapshot().await.unwrap();
    let credential = &snapshot.credentials["credential/operator"].authority;
    assert!(!credential.execution_enabled);
    assert_eq!(credential.ceiling.effects, Vec::new());
    let action = acteon_core::Action::new("prod", "acme", "incident", "execute", json!({}));
    assert!(f.runtime.verify_request(&action, &f.proof).await.is_err());
    let publication = serde_json::from_value(json!({
        "namespace":"prod","tenant":"acme","change_id":"archive-cannot-issue",
        "expected_revision":0,"reason":"attempt to issue live authority",
        "permit":{"id":"forbidden","revision":1,"subject":credential.ceiling.subject,
            "routes":[{"provider":"incident","action_type":"execute"}],"valid_from_ms":0,
            "limits":{"max_units":1,"max_concurrent":1,"deadline_ms":4_102_444_800_000_i64}}
    }))
    .unwrap();
    assert!(matches!(
        f.runtime
            .publish_governance_permit(publication, &f.proof)
            .await,
        Err(ManagementError::Forbidden)
    ));
    let intervention = serde_json::from_value(json!({
        "namespace":"prod","tenant":"acme","change_id":"archive-cannot-revoke",
        "reason":"attempt unrelated management mutation",
        "change":{"kind":"revoke_subject","subject":credential.ceiling.subject}
    }))
    .unwrap();
    assert!(matches!(
        f.runtime.intervene_governance(intervention, &f.proof).await,
        Err(ManagementError::Forbidden)
    ));
    assert_eq!(
        serde_json::to_value(coordinator.snapshot().await.unwrap()).unwrap(),
        serde_json::to_value(snapshot).unwrap()
    );
}

struct RegistryHttpFixture {
    provider: Arc<AuthProvider>,
    state: Arc<acteon_state::testing::faults::FaultStore>,
    app: Router,
}
async fn registry_http_fixture(agents: Vec<String>) -> RegistryHttpFixture {
    let state = Arc::new(acteon_state::testing::faults::FaultStore::new(Arc::new(
        MemoryStateStore::new(),
    )));
    let mut configuration = config();
    configuration.scopes[0].managers[0].agents = agents;
    let runtime = Arc::new(runtime(&registry(), &configuration, state.clone()).await);
    let mut tables = auth();
    tables.api_keys[0].grants[0].providers = vec!["*".into()];
    tables.api_keys[0].grants[0].actions = vec!["*".into()];
    let provider = Arc::new(
        AuthProvider::new_with_scope_projection(
            &tables,
            state.clone(),
            authority(state.clone()).await,
            runtime.projectors(),
        )
        .await
        .unwrap(),
    );
    RegistryHttpFixture {
        app: history_router(state.clone(), runtime, provider.clone()),
        provider,
        state,
    }
}
fn registry_request(id: &str) -> serde_json::Value {
    json!({
        "namespace":"prod", "tenant":"acme", "agent_id":"maya",
        "change_id":id, "expected_registry_revision":0, "projection":"agent",
        "expected_projection_version":null,
        "value":acteon_core::Agent::new("maya", "prod", "acme"), "reason":"reviewed registry update"
    })
}
async fn registry_http(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<&serde_json::Value>,
) -> (u16, serde_json::Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("authorization", "Bearer operator-secret")
                .header("content-type", "application/json")
                .header("x-acteon-principal", "forged-admin")
                .body(body.map_or_else(Body::empty, |body| {
                    Body::from(serde_json::to_vec(&http_input(body)).unwrap())
                }))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status().as_u16();
    if uri.starts_with("/v1/governance/registry") {
        assert_eq!(
            response.headers()[axum::http::header::CACHE_CONTROL],
            "no-store"
        );
    }
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}
fn registry_agent_key() -> acteon_state::StateKey {
    acteon_state::StateKey::new("prod", "acme", acteon_state::KeyKind::BusAgent, "maya")
}

fn sized_registry_request(projection: &str, bytes: usize, unicode: bool) -> serde_json::Value {
    let mut request = registry_request("sized-projection");
    request["projection"] = json!(projection);
    if projection == "card" {
        let mut card = acteon_core::AgentCard::new("maya", "prod", "acme", "Maya", "1");
        let mut skill = acteon_core::Skill::new("work");
        skill.input_schema = Some(json!({"type":"object", "description":""}));
        card.skills.push(skill);
        card.interfaces
            .push(acteon_core::bus_agent_card::Interface {
                kind: "rest".into(),
                url: "https://peer.example/a2a".into(),
            });
        request["value"] = json!(card);
    } else {
        request["value"]["display_name"] = json!("");
    }
    let base = serde_json::to_vec(&request["value"]).unwrap().len();
    let padding = bytes.checked_sub(base).unwrap();
    let text = if unicode {
        format!("{}{}", "é".repeat(padding / 2), "x".repeat(padding % 2))
    } else {
        "x".repeat(padding)
    };
    if projection == "card" {
        request["value"]["skills"][0]["inputSchema"]["description"] = json!(text);
    } else {
        request["value"]["display_name"] = json!(text);
    }
    assert_eq!(serde_json::to_vec(&request["value"]).unwrap().len(), bytes);
    request
}

mod federation_and_policy;
mod history;
mod reconciliation_and_registry;
