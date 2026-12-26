//! Shared server installation against the configured backend, without wire proof.
mod agent_driver;
mod agent_service_error;
pub use agent_service_error::AgentServiceError;
mod agent_services;
mod federation;
mod federation_export;
pub use agent_driver::AgentServiceDriver;
pub use agent_services::{
    AgentServiceAcceptance, AgentServiceAuthorizationOpen, AgentServiceAuthorizationResolve,
    AgentServiceContinuation, AgentServiceInitialPushConfig, AgentServiceListPage,
    AgentServiceListPosition, AgentServiceListRequest, AgentServiceObservation, AgentServiceParent,
    AgentServiceRequest, AgentServiceTaskObservation,
};
pub use federation::{
    FederationAgentInvocation, FederationCapabilityAdmission, FederationImportAdmission,
};
pub use federation_export::{AgentFederationExportRequest, FederationExportRuntimeError};
mod management;
pub use management::{
    FederationDeliveryEvidencePage, ManagementError, TrustedFederationFinalityInstallation,
    TrustedReconciliationInstallation,
};
mod peer_transport;
pub use peer_transport::{
    AgentPeerAuthorizationInvocation, AgentPeerAuthorizationRequest, AgentPeerCancelInvocation,
    AgentPeerCancelRequest, AgentPeerContinuationInvocation, AgentPeerContinuationRequest,
    AgentPeerDiscoveryInvocation, AgentPeerDiscoveryRequest, AgentPeerInvocation,
    AgentPeerRefreshInvocation, AgentPeerRefreshRequest, AgentPeerToolRequest,
    AgentPeerTransportError,
};
use std::{collections::BTreeMap, sync::Arc};

use acteon_core::{Action, ActionOutcome};
use acteon_executor::{
    ExecutorConfig, GovernedProviderMediator, ProviderExecutionAdmission,
    ProviderExecutionAuthority, ProviderExecutionMediator, ProviderInvocation,
    governed::GovernedProviderExecutor,
};
use acteon_governance::{
    AuthorityCoordinator, CoordinatorLimits,
    context::{ContextSigningKey, ExecutionContextHandle, TrustedContextStore},
    permit::{ExecutionPermit, PermitReference},
};
use acteon_state::StateStore;
use acteon_time::Clock;
use sha2::{Digest, Sha256};

use super::{
    AuthenticatedProviderAdmission, ExecutionProviderRegistry, PreparedExecutionScope,
    ProviderAdmissionRequest,
};
use crate::auth::projection::{AuthenticatedExecutionConfiguration, CredentialPolicyProjector};

pub struct ExecutionRuntimeDependencies {
    pub state: Arc<dyn StateStore>,
    pub executor: ExecutorConfig,
    pub clock: Arc<dyn Clock>,
    pub stream_tx: Option<tokio::sync::broadcast::Sender<acteon_core::StreamEvent>>,
    pub audit: Option<Arc<dyn acteon_audit::store::AuditStore>>,
    pub encryptor: Option<Arc<acteon_crypto::PayloadEncryptor>>,
    pub outbound_tls: Option<Arc<acteon_crypto::tls::LoadedTlsClientConfig>>,
    pub signing_key: zeroize::Zeroizing<Vec<u8>>,
}
impl ExecutionRuntimeDependencies {
    fn handoffs(
        &self,
        namespace: &str,
        tenant: &str,
    ) -> Result<Arc<acteon_executor::plan::handoff::PlanHandoffStore>, String> {
        let mut store = acteon_executor::plan::handoff::PlanHandoffStore::new(
            self.state.clone(),
            namespace,
            tenant,
        )
        .map_err(|_| "invalid plan handoff scope")?;
        if let Some(encryptor) = &self.encryptor {
            store = store.with_encryptor(encryptor.clone());
        }
        Ok(Arc::new(store))
    }

    fn history(
        &self,
        coordinator: &AuthorityCoordinator,
        contexts: Arc<TrustedContextStore>,
    ) -> acteon_executor::governed::history::HistoricalProviderStore {
        acteon_executor::governed::history::HistoricalProviderStore::new(
            self.state.clone(),
            coordinator.clone(),
            contexts,
            self.encryptor.clone(),
        )
    }
}

struct InstalledScope {
    prepared: PreparedExecutionScope,
    coordinator: AuthorityCoordinator,
    contexts: Arc<TrustedContextStore>,
    handoffs: Arc<acteon_executor::plan::handoff::PlanHandoffStore>,
    history: acteon_executor::governed::history::HistoricalProviderStore,
    agents: BTreeMap<String, Arc<acteon_gateway::agent_runtime::AgentProviderRuntime>>,
    agent_bindings:
        BTreeMap<(String, String), Arc<acteon_gateway::agent_runtime::AgentProviderRuntime>>,
    authorization_verifiers: AuthorizationVerifierMap,
    peer_mesh: InstalledPeerMesh,
    federation_capability: Option<InstalledFederationCapabilityPublisher>,
    federation_exports: FederationExportMap,
    reconciliation: Option<acteon_executor::governed::reconciliation::ProviderReconciliationStore>,
    federation_finality:
        Option<acteon_executor::federation_transport::FederationDeliveryFinalityReconciler>,
}
type PeerTransportKey = (String, String, String);
type AuthorizationVerifierKey = (String, u64);
type AuthorizationVerifierMap =
    BTreeMap<AuthorizationVerifierKey, Arc<dyn acteon_gateway::TaskAuthorizationVerifier>>;
type FederationExportKey = (String, String);
type FederationExportMap = BTreeMap<FederationExportKey, InstalledFederationExport>;
struct InstalledFederationExport {
    declaration: crate::config::FederationExportConfig,
    profile_digest: String,
    exporters: BTreeMap<u64, Arc<acteon_executor::federation_export::GovernedFederationExporter>>,
    binding_digests: BTreeMap<u64, String>,
}
struct InstalledPeerMesh {
    registry: Option<Arc<acteon_executor::delegation::ApprovedPeerRegistry>>,
    transports: BTreeMap<PeerTransportKey, Arc<acteon_executor::delegation::DurablePeerTransport>>,
}
struct InstalledFederationCapabilityPublisher {
    signer: acteon_governance::federation::FederationCapabilitySigner,
    key_id: String,
    issuer_epoch: u64,
    lifetime_ms: i64,
    protocol_revision: String,
    authentication_schemes: Vec<String>,
    peer_finality: bool,
}
pub struct ExecutionAuthorityRuntime {
    state: Arc<dyn StateStore>,
    scopes: BTreeMap<(String, String), InstalledScope>,
    projectors: Vec<Arc<CredentialPolicyProjector>>,
    mediator: Arc<dyn ProviderExecutionMediator>,
    clock: Arc<dyn Clock>,
    encryptor: Option<Arc<acteon_crypto::PayloadEncryptor>>,
}
struct InstalledScopeAgents {
    agents: BTreeMap<String, Arc<acteon_gateway::agent_runtime::AgentProviderRuntime>>,
    agent_bindings:
        BTreeMap<(String, String), Arc<acteon_gateway::agent_runtime::AgentProviderRuntime>>,
}

impl ExecutionAuthorityRuntime {
    fn install_scope_executors(
        registry: &ExecutionProviderRegistry,
        prepared: &PreparedExecutionScope,
        coordinator: &AuthorityCoordinator,
        contexts: &Arc<TrustedContextStore>,
        dependencies: &ExecutionRuntimeDependencies,
        executors: &mut Vec<GovernedProviderExecutor>,
    ) -> Result<(), String> {
        let declaration = prepared.declaration();
        for route in &declaration.routes {
            let actual = &registry.entries[&route.provider].actual;
            let probe = Action::new(
                declaration.namespace.as_str(),
                declaration.tenant.as_str(),
                route.provider.as_str(),
                &route.action_type,
                serde_json::Value::Null,
            );
            let binding = prepared
                .catalog()
                .resolve(&probe, actual)
                .map_err(|_| "unqualified runtime provider")?;
            // Each driver retains shared concurrency across requests.
            executors.push(
                GovernedProviderExecutor::new(
                    dependencies.state.clone(),
                    coordinator.clone(),
                    contexts.clone(),
                    binding.clone(),
                    dependencies.executor.clone(),
                    dependencies.clock.clone(),
                    dependencies.encryptor.clone(),
                )
                .map_err(|_| "invalid execution driver")?,
            );
        }
        Ok(())
    }

    fn install_scope_agents(
        prepared: &PreparedExecutionScope,
        coordinator: &AuthorityCoordinator,
        contexts: &Arc<TrustedContextStore>,
        dependencies: &ExecutionRuntimeDependencies,
    ) -> Result<InstalledScopeAgents, String> {
        let mut agents = BTreeMap::new();
        let mut agent_bindings = BTreeMap::new();
        for (id, agent) in &prepared.agents {
            let runtime = acteon_gateway::agent_runtime::AgentProviderRuntime::new_trusted(
                acteon_gateway::agent_runtime::AgentRuntimeDependencies {
                    state: dependencies.state.clone(),
                    coordinator: coordinator.clone(),
                    contexts: contexts.clone(),
                    clock: dependencies.clock.clone(),
                    stream_tx: dependencies.stream_tx.clone(),
                    audit: dependencies.audit.clone(),
                    encryptor: dependencies.encryptor.clone(),
                },
                agent.binding.clone(),
                agent.bound.clone(),
                dependencies.executor.clone(),
            )
            .map_err(|_| "invalid agent runtime")?;
            let runtime = Arc::new(runtime);
            if agent_bindings.values().any(
                |installed: &Arc<acteon_gateway::agent_runtime::AgentProviderRuntime>| {
                    installed.binding_digest() == agent.binding.digest()
                },
            ) {
                return Err("duplicate agent runtime binding".into());
            }
            agent_bindings.insert(
                (id.clone(), agent.binding.digest().to_owned()),
                runtime.clone(),
            );
            agents.insert(id.clone(), runtime);
        }
        for ((id, digest), agent) in &prepared.retained_agents {
            let runtime = Arc::new(
                acteon_gateway::agent_runtime::AgentProviderRuntime::new_trusted(
                    acteon_gateway::agent_runtime::AgentRuntimeDependencies {
                        state: dependencies.state.clone(),
                        coordinator: coordinator.clone(),
                        contexts: contexts.clone(),
                        clock: dependencies.clock.clone(),
                        stream_tx: dependencies.stream_tx.clone(),
                        audit: dependencies.audit.clone(),
                        encryptor: dependencies.encryptor.clone(),
                    },
                    agent.binding.clone(),
                    agent.bound.clone(),
                    dependencies.executor.clone(),
                )
                .map_err(|_| "invalid retained agent runtime")?,
            );
            if agent.agent_id != *id
                || agent.binding.digest() != digest
                || agent_bindings
                    .values()
                    .any(|installed| installed.binding_digest() == agent.binding.digest())
                || agent_bindings
                    .insert((id.clone(), digest.clone()), runtime)
                    .is_some()
            {
                return Err("duplicate retained agent runtime".into());
            }
        }
        Ok(InstalledScopeAgents {
            agents,
            agent_bindings,
        })
    }

    /// Prepare must already have validated the entire deployment. Qualification,
    /// context keys and executor settings are checked before backend mutation.
    pub async fn install(
        registry: &ExecutionProviderRegistry,
        prepared: Vec<PreparedExecutionScope>,
        dependencies: ExecutionRuntimeDependencies,
    ) -> Result<Self, String> {
        Self::preflight(registry, &prepared, &dependencies)?;
        let mut scopes = BTreeMap::new();
        let mut projectors = Vec::new();
        let mut executors = Vec::new();
        for prepared in prepared {
            let declaration = prepared.declaration();
            let coordinator = if declaration.bootstrap {
                AuthorityCoordinator::initialize(
                    dependencies.state.clone(),
                    &declaration.namespace,
                    &declaration.tenant,
                    CoordinatorLimits::default(),
                )
                .await
            } else {
                AuthorityCoordinator::connect(
                    dependencies.state.clone(),
                    &declaration.namespace,
                    &declaration.tenant,
                )
                .await
            }
            .map_err(|_| "execution scope unavailable or requires reviewed cutover")?;
            projectors.push(Arc::new(prepared.projector(coordinator.clone()).await?));
            let contexts = Arc::new(
                TrustedContextStore::new(
                    dependencies.state.clone(),
                    coordinator.clone(),
                    "acteon.server.execution.v1".into(),
                    "deployment-v1".into(),
                    vec![
                        ContextSigningKey::new(
                            "deployment-v1".into(),
                            dependencies.signing_key.to_vec(),
                        )
                        .map_err(|_| "invalid execution signing key")?,
                    ],
                )
                .map_err(|_| "invalid execution context store")?,
            );
            Self::install_scope_executors(
                registry,
                &prepared,
                &coordinator,
                &contexts,
                &dependencies,
                &mut executors,
            )?;
            let InstalledScopeAgents {
                agents,
                agent_bindings,
            } = Self::install_scope_agents(&prepared, &coordinator, &contexts, &dependencies)?;
            let peer_mesh = Self::install_peer_transports(&prepared, &coordinator, &dependencies)?;
            let federation_capability =
                Self::install_federation_capability(&prepared, &dependencies)?;
            let federation_exports =
                Self::install_federation_exports(&prepared, &coordinator, &dependencies)?;
            let authorization_verifiers =
                Self::install_authorization_verifiers(&prepared, &dependencies)?;
            let handoffs = dependencies.handoffs(&declaration.namespace, &declaration.tenant)?;
            let history = dependencies.history(&coordinator, contexts.clone());
            scopes.insert(
                (declaration.namespace.clone(), declaration.tenant.clone()),
                InstalledScope {
                    prepared,
                    coordinator,
                    contexts,
                    handoffs,
                    history,
                    agents,
                    agent_bindings,
                    authorization_verifiers,
                    peer_mesh,
                    federation_capability,
                    federation_exports,
                    reconciliation: None,
                    federation_finality: None,
                },
            );
        }
        Ok(Self {
            state: dependencies.state,
            scopes,
            projectors,
            mediator: Arc::new(if executors.is_empty() {
                GovernedProviderMediator::deny_all()
            } else {
                GovernedProviderMediator::new(executors)?
            }),
            clock: dependencies.clock,
            encryptor: dependencies.encryptor,
        })
    }
    fn preflight(
        registry: &ExecutionProviderRegistry,
        prepared: &[PreparedExecutionScope],
        dependencies: &ExecutionRuntimeDependencies,
    ) -> Result<(), String> {
        if prepared.is_empty()
            || prepared.len() > 128
            || dependencies.executor.max_retries >= 32
            || dependencies.executor.max_concurrent == 0
            || dependencies.executor.execution_timeout.is_zero()
            || prepared
                .iter()
                .map(|scope| scope.declaration().routes.len())
                .sum::<usize>()
                > 4096
        {
            return Err("invalid execution runtime".into());
        }
        ContextSigningKey::new("deployment-v1".into(), dependencies.signing_key.to_vec())
            .map_err(|_| "invalid execution signing key")?;
        let mut identities = std::collections::BTreeSet::new();
        for scope in prepared {
            let declaration = scope.declaration();
            if !identities.insert((&declaration.namespace, &declaration.tenant)) {
                return Err("duplicate execution runtime scope".into());
            }
            for route in &declaration.routes {
                let actual = &registry
                    .entries
                    .get(&route.provider)
                    .ok_or("missing actual provider")?
                    .actual;
                let probe = Action::new(
                    declaration.namespace.as_str(),
                    declaration.tenant.as_str(),
                    route.provider.as_str(),
                    &route.action_type,
                    serde_json::Value::Null,
                );
                scope
                    .catalog()
                    .resolve(&probe, actual)
                    .map_err(|_| "runtime registration differs from preparation")?;
            }
        }
        Ok(())
    }

    fn install_peer_transports(
        prepared: &PreparedExecutionScope,
        coordinator: &AuthorityCoordinator,
        dependencies: &ExecutionRuntimeDependencies,
    ) -> Result<InstalledPeerMesh, String> {
        use acteon_executor::delegation::{
            ApprovedPeerRegistry, DurablePeerTransport, PeerTransportDependencies,
        };
        if !prepared.peer_transport.enabled || prepared.agents.is_empty() {
            return Ok(InstalledPeerMesh {
                registry: None,
                transports: BTreeMap::new(),
            });
        }
        let declaration = prepared.declaration();
        let registry = Arc::new(
            ApprovedPeerRegistry::new_trusted(
                dependencies.state.clone(),
                &declaration.namespace,
                &declaration.tenant,
                prepared
                    .agents
                    .values()
                    .map(|agent| agent.binding.clone())
                    .collect(),
            )
            .map_err(|_| "invalid installed peer registry")?,
        );
        let policy = acteon_http::OutboundPolicy {
            internal_hosts: prepared.peer_transport.internal_hosts.clone(),
        };
        let timeout = std::time::Duration::from_millis(prepared.peer_transport.timeout_ms);
        let mut transports = BTreeMap::new();
        for (source_id, source) in &prepared.agents {
            if source.declaration.onward_agents.is_empty() {
                continue;
            }
            let credential = zeroize::Zeroizing::new(
                std::env::var(&source.declaration.recipient_key_env)
                    .map_err(|_| "agent peer source credential unavailable")?,
            );
            for target_id in &source.declaration.onward_agents {
                let target = prepared
                    .agents
                    .get(target_id)
                    .ok_or("agent peer target lost qualification")?;
                policy
                    .validate_url(target.binding.endpoint())
                    .map_err(|_| "agent peer target refused by outbound policy")?;
                let capability = target.declaration.submission_capability;
                let capability_revision = match capability {
                    acteon_executor::delegation::PeerSubmissionCapability::AtMostOnce => {
                        "at-most-once"
                    }
                    acteon_executor::delegation::PeerSubmissionCapability::VerifiedIdempotent => {
                        "verified-idempotent"
                    }
                };
                let adapter_revision = format!(
                    "{}-{capability_revision}",
                    prepared.peer_transport.adapter_revision
                );
                let builder = peer_http_builder(dependencies)?;
                let adapter = Arc::new(
                    super::ActeonPeerHttpAdapter::new_trusted_with_builder(
                        target.binding.digest(),
                        &adapter_revision,
                        acteon_crypto::SecretString::new(credential.as_str().to_owned().into()),
                        capability,
                        builder,
                        policy.clone(),
                        timeout,
                    )
                    .map_err(|_| "invalid agent peer HTTP adapter")?,
                );
                let transport = DurablePeerTransport::new_trusted(
                    PeerTransportDependencies {
                        state: dependencies.state.clone(),
                        coordinator: coordinator.clone(),
                        clock: dependencies.clock.clone(),
                        encryptor: dependencies.encryptor.clone(),
                    },
                    adapter,
                    timeout,
                )
                .map_err(|_| "invalid durable agent peer transport")?;
                let key = (
                    source_id.clone(),
                    target_id.clone(),
                    target.declaration.skill.clone(),
                );
                if transports.insert(key, Arc::new(transport)).is_some() {
                    return Err("duplicate installed agent peer transport".into());
                }
            }
        }
        Ok(InstalledPeerMesh {
            registry: Some(registry),
            transports,
        })
    }

    fn install_federation_capability(
        prepared: &PreparedExecutionScope,
        dependencies: &ExecutionRuntimeDependencies,
    ) -> Result<Option<InstalledFederationCapabilityPublisher>, String> {
        let Some(config) = prepared
            .declaration()
            .federation
            .as_ref()
            .and_then(|federation| federation.capability_publisher.as_ref())
        else {
            return Ok(None);
        };
        let capability_secret = federation_signer_secret(&config.signer_key_env)?;
        let signer = acteon_governance::federation::FederationCapabilitySigner::from_secret(
            capability_secret,
        );
        if signer.verifying_key_hex() != config.verifying_key {
            return Err("federation capability signer differs from reviewed public key".into());
        }
        // Key-domain separation is checked by material as well as by env name.
        if capability_secret.as_slice() == dependencies.signing_key.as_slice()
            || hex::decode(dependencies.signing_key.as_slice())
                .is_ok_and(|decoded| decoded == capability_secret)
            || prepared
                .declaration()
                .federation
                .as_ref()
                .into_iter()
                .flat_map(|federation| &federation.exports)
                .flat_map(|export| &export.epochs)
                .filter_map(|epoch| federation_signer_secret(&epoch.signer_key_env).ok())
                .any(|secret| secret == capability_secret)
            || prepared
                .declaration()
                .federation
                .as_ref()
                .into_iter()
                .flat_map(|federation| &federation.exports)
                .flat_map(|export| &export.epochs)
                .filter_map(|epoch| std::env::var(&epoch.credential_env).ok())
                .any(|credential| {
                    credential.as_bytes() == capability_secret.as_slice()
                        || credential == hex::encode(capability_secret)
                })
        {
            return Err("federation capability signer requires dedicated key material".into());
        }
        Ok(Some(InstalledFederationCapabilityPublisher {
            signer,
            key_id: config.key_id.clone(),
            issuer_epoch: config.issuer_epoch,
            lifetime_ms: config.lifetime_ms,
            protocol_revision: config.protocol_revision.clone(),
            authentication_schemes: config.authentication_schemes.clone(),
            peer_finality: config.peer_finality,
        }))
    }

    fn install_federation_exports(
        prepared: &PreparedExecutionScope,
        coordinator: &AuthorityCoordinator,
        dependencies: &ExecutionRuntimeDependencies,
    ) -> Result<FederationExportMap, String> {
        use acteon_executor::federation_export::{
            FederationExportDependencies, GovernedFederationExporter,
        };
        let Some(federation) = &prepared.declaration().federation else {
            return Ok(BTreeMap::new());
        };
        let mut installed = BTreeMap::new();
        for declaration in &federation.exports {
            let profile_digest =
                federation_export::profile_binding_digest(declaration, &federation.local_audience)
                    .map_err(|_| "invalid federation export profile binding")?;
            let timeout = std::time::Duration::from_millis(declaration.timeout_ms);
            let mut exporters = BTreeMap::new();
            let mut binding_digests = BTreeMap::new();
            for epoch in &declaration.epochs {
                let signer_secret = federation_signer_secret(&epoch.signer_key_env)?;
                let credential = acteon_crypto::SecretString::new(
                    std::env::var(&epoch.credential_env)
                        .map_err(|_| "federation export credential unavailable")?
                        .into(),
                );
                let binding_digest =
                    federation_export_binding_digest(declaration, epoch, dependencies)?;
                if binding_digests
                    .insert(epoch.issuer_epoch, binding_digest.clone())
                    .is_some()
                {
                    return Err("duplicate federation export binding epoch".into());
                }
                let transport = federation_transport_for_epoch(
                    declaration,
                    epoch,
                    &federation.local_audience,
                    &binding_digest,
                    credential,
                    dependencies,
                    timeout,
                )?;
                let profile = declaration.qualify_epoch(
                    epoch,
                    &prepared.declaration().namespace,
                    &prepared.declaration().tenant,
                    &federation.local_audience,
                )?;
                let exporter = Arc::new(
                    GovernedFederationExporter::new_trusted(
                        FederationExportDependencies {
                            coordinator: coordinator.clone(),
                            clock: dependencies.clock.clone(),
                            transport,
                        },
                        signer_secret,
                        profile,
                    )
                    .map_err(|_| "invalid governed federation exporter")?,
                );
                if exporters.insert(epoch.issuer_epoch, exporter).is_some() {
                    return Err("duplicate installed federation export epoch".into());
                }
            }
            if !exporters.contains_key(&declaration.active_epoch) {
                return Err("active federation export epoch is not installed".into());
            }
            let key = (declaration.source_agent_id.clone(), declaration.id.clone());
            if installed
                .insert(
                    key,
                    InstalledFederationExport {
                        declaration: declaration.clone(),
                        profile_digest,
                        exporters,
                        binding_digests,
                    },
                )
                .is_some()
            {
                return Err("duplicate installed federation export".into());
            }
        }
        Ok(installed)
    }

    fn install_authorization_verifiers(
        prepared: &PreparedExecutionScope,
        dependencies: &ExecutionRuntimeDependencies,
    ) -> Result<AuthorizationVerifierMap, String> {
        let mut installed = BTreeMap::new();
        for config in &prepared.authorization_verifiers {
            let credential = acteon_crypto::SecretString::new(
                std::env::var(&config.credential_env)
                    .map_err(|_| "task authorization verifier credential unavailable")?
                    .into(),
            );
            let verifier = crate::execution_authority::authorization_http::TaskAuthorizationHttpVerifier::new_trusted_with_builder(
                config.id.clone(),
                config.revision,
                config.endpoint.clone(),
                credential,
                peer_http_builder(dependencies)?,
                acteon_http::OutboundPolicy { internal_hosts: config.internal_hosts.clone() },
                std::time::Duration::from_millis(config.timeout_ms),
            ).map_err(|_| "invalid task authorization verifier")?;
            if installed
                .insert(
                    (config.id.clone(), config.revision),
                    Arc::new(verifier) as Arc<dyn acteon_gateway::TaskAuthorizationVerifier>,
                )
                .is_some()
            {
                return Err("duplicate installed task authorization verifier".into());
            }
        }
        Ok(installed)
    }
    /// Publish independent permits only after authentication configuration and
    /// every scope projection have succeeded, before exposing the listener.
    pub async fn publish_deployment_permits(
        &self,
        authentication: Option<&crate::auth::AuthProvider>,
    ) -> Result<(), String> {
        self.validate_agent_credentials(authentication).await?;
        for scope in self.scopes.values() {
            Self::publish_agent_registry(&scope.prepared, &scope.coordinator, self.clock.as_ref())
                .await?;
        }
        for scope in self.scopes.values() {
            Self::publish_permits(&scope.prepared, &scope.coordinator, self.clock.as_ref()).await?;
            Self::publish_agent_grants(&scope.prepared, &scope.coordinator, self.clock.as_ref())
                .await?;
        }
        Ok(())
    }

    async fn publish_permits(
        prepared: &PreparedExecutionScope,
        coordinator: &AuthorityCoordinator,
        clock: &dyn Clock,
    ) -> Result<(), String> {
        let declaration = prepared.declaration();
        for permit in &declaration.permits {
            let definitions = prepared
                .catalog()
                .definitions(&declaration.namespace, &declaration.tenant);
            let mut effects = permit
                .routes
                .iter()
                .map(|route| {
                    definitions
                        .iter()
                        .find(|definition| {
                            definition.provider == route.provider
                                && definition.action_type == route.action_type
                        })
                        .map(|definition| definition.effect.clone())
                        .ok_or("permit route is not qualified")
                })
                .collect::<Result<Vec<_>, _>>()?;
            for name in &permit.chains {
                let chain = declaration
                    .chains
                    .iter()
                    .find(|chain| chain.name == *name && chain.subjects.contains(&permit.subject))
                    .ok_or("permit chain is not declared")?;
                effects.push(chain.effect(&declaration.namespace, &declaration.tenant)?);
            }
            for name in &permit.agents {
                let agent = prepared
                    .agents
                    .get(name)
                    .ok_or("permit agent is not declared")?;
                if !agent
                    .declaration
                    .grants
                    .iter()
                    .any(|grant| grant.source == permit.subject)
                {
                    return Err("permit agent source is not declared".into());
                }
                effects.push(agent.binding.ingress_effect().clone());
            }
            for id in &permit.federation_exports {
                let export = declaration
                    .federation
                    .as_ref()
                    .and_then(|federation| {
                        federation.exports.iter().find(|export| export.id == *id)
                    })
                    .ok_or("permit federation export is not declared")?;
                if export.active_epoch()?.grant.source != permit.subject {
                    return Err("permit federation export source is not declared".into());
                }
                effects.push(export.local_effect(&declaration.namespace, &declaration.tenant)?);
            }
            let change = format!(
                "deployment-permit/{:x}",
                Sha256::digest(
                    serde_json::to_vec(&(&permit.id, permit.revision))
                        .map_err(|_| "invalid permit identity")?
                )
            );
            coordinator
                .publish_permit(
                    &change,
                    ExecutionPermit {
                        id: permit.id.clone(),
                        revision: permit.revision,
                        subject: permit.subject.clone(),
                        effects,
                        valid_from_ms: permit.valid_from_ms,
                        limits: permit.limits.clone(),
                    },
                    permit.revision - 1,
                    &prepared.issuance,
                    &coordinator
                        .snapshot()
                        .await
                        .map_err(|_| "execution scope unavailable")?
                        .stamp(),
                    "explicit deployment permit",
                    clock.now().timestamp_millis(),
                )
                .await
                .map_err(|_| "deployment permit publication refused")?;
        }
        Ok(())
    }
    /// Host-owned chain admission. The job ID and admission identity must be
    /// retained by the authoritative chain work record before work is indexed.
    /// Saving the accepted plan does not start a provider effect.
    pub async fn admit_chain_job(
        &self,
        job_id: uuid::Uuid,
        request: super::RootPlanRequest<'_>,
    ) -> Result<super::CapturedChainPlan, String> {
        let scope = self
            .scopes
            .get(&(
                request.action.namespace.as_str().into(),
                request.action.tenant.as_str().into(),
            ))
            .ok_or("execution scope is not declared")?;
        scope
            .prepared
            .admit_pinned_chain_job(
                job_id,
                request,
                &scope.coordinator,
                &scope.contexts,
                &scope.handoffs,
                self.clock.as_ref(),
            )
            .await
    }
    /// Historical host recovery from an authoritative owned work record. Wire
    /// references alone are not ownership proof. Current child admission and
    /// effect registration remain mandatory before any new provider invocation.
    pub async fn recover_chain_job(
        &self,
        namespace: &str,
        tenant: &str,
        job_id: uuid::Uuid,
    ) -> Result<acteon_executor::plan::handoff::RecoveredPlanJob, String> {
        let scope = self
            .scopes
            .get(&(namespace.into(), tenant.into()))
            .ok_or("execution scope is not declared")?;
        scope
            .handoffs
            .recover(job_id, scope.prepared.catalog().clone(), &scope.contexts)
            .await
            .map_err(|_| "accepted plan handoff cannot be recovered".to_string())
    }
    #[must_use]
    pub fn mediator(&self) -> Arc<dyn ProviderExecutionMediator> {
        self.mediator.clone()
    }
    #[must_use]
    pub fn projectors(&self) -> Vec<Arc<CredentialPolicyProjector>> {
        self.projectors.clone()
    }

    pub async fn verify_request(
        &self,
        action: &Action,
        authentication: &AuthenticatedExecutionConfiguration,
    ) -> Result<(), String> {
        let scope = self
            .scopes
            .get(&(
                action.namespace.as_str().into(),
                action.tenant.as_str().into(),
            ))
            .ok_or("execution scope is not declared")?;
        let binding = authentication
            .scope(action.namespace.as_str(), action.tenant.as_str())
            .map_err(|_| "private scope authentication unavailable")?;
        scope
            .prepared
            .verify_authenticated_scope(
                &binding,
                &scope.coordinator,
                self.clock.now().timestamp_millis(),
            )
            .await?;
        Ok(())
    }

    /// A replay marker binds stable authenticated ownership and original input.
    /// The current permit gate remains mandatory even when a marker matches.
    pub fn request_marker(
        &self,
        action: &Action,
        authentication: &AuthenticatedExecutionConfiguration,
        permits: &[PermitReference],
    ) -> Result<String, String> {
        let binding = authentication
            .scope(action.namespace.as_str(), action.tenant.as_str())
            .map_err(|_| "scope authentication unavailable")?;
        let input = acteon_executor::governed::governed_provider_input_digest(action)
            .map_err(|_| "invalid original work")?;
        let permit_tag = acteon_governance::permit::permit_revision_tag(permits)
            .map_err(|_| "invalid permit references")?;
        let bytes = serde_json::to_vec(&(
            "acteon.server.execution.replay.v1",
            binding.authentication_source().principal(),
            &binding.credential_reference().id,
            input,
            permit_tag,
        ))
        .map_err(|_| "invalid replay binding")?;
        Ok(format!("governed:{:x}", Sha256::digest(bytes)))
    }

    pub async fn dispatch(
        &self,
        gateway: &acteon_gateway::Gateway,
        action: Action,
        caller: &acteon_core::Caller,
        authentication: &AuthenticatedExecutionConfiguration,
        permits: &[PermitReference],
        replay_ttl: Option<u64>,
    ) -> Result<ActionOutcome, acteon_gateway::GatewayError> {
        let scope = self
            .scopes
            .get(&(
                action.namespace.as_str().into(),
                action.tenant.as_str().into(),
            ))
            .ok_or_else(|| {
                acteon_gateway::GatewayError::Configuration(
                    "execution scope is not declared".into(),
                )
            })?;
        let binding = authentication
            .scope(action.namespace.as_str(), action.tenant.as_str())
            .map_err(|_| {
                acteon_gateway::GatewayError::Configuration(
                    "private scope authentication unavailable".into(),
                )
            })?;
        let key = action.id.to_string();
        let admission = scope.prepared.provider_admission(
            ProviderAdmissionRequest {
                admission_key: &key,
                handle: ExecutionContextHandle::new(),
                execution_id: uuid::Uuid::new_v4(),
                authentication: &binding,
                permits,
            },
            &scope.coordinator,
            &scope.contexts,
            self.clock.as_ref(),
        );
        let replay = replay_ttl
            .map(|ttl| {
                self.request_marker(&action, authentication, permits)
                    .map(|marker| {
                        (
                            acteon_state::StateKey::new(
                                action.namespace.clone(),
                                action.tenant.clone(),
                                acteon_state::KeyKind::Custom("action_replay".into()),
                                action.id.to_string(),
                            ),
                            marker,
                            std::time::Duration::from_secs(ttl),
                        )
                    })
            })
            .transpose()
            .map_err(|_| {
                acteon_gateway::GatewayError::Configuration(
                    "execution replay binding unavailable".into(),
                )
            })?;
        let admission = admission.with_chain_handoffs(&scope.handoffs);
        let admission = ReplayBoundAdmission {
            inner: admission,
            state: self.state.as_ref(),
            replay,
        };
        gateway
            .dispatch_with_execution_admission(action, Some(caller), &admission)
            .await
    }
}

fn peer_http_builder(
    dependencies: &ExecutionRuntimeDependencies,
) -> Result<reqwest::ClientBuilder, String> {
    dependencies.outbound_tls.as_ref().map_or_else(
        || Ok(reqwest::Client::builder().use_rustls_tls()),
        |tls| {
            tls.client_builder()
                .map_err(|_| "invalid agent peer TLS client".into())
        },
    )
}

fn federation_signer_secret(env_name: &str) -> Result<[u8; 32], String> {
    let encoded = zeroize::Zeroizing::new(
        std::env::var(env_name).map_err(|_| "federation export signer unavailable")?,
    );
    let mut secret = [0_u8; 32];
    hex::decode_to_slice(encoded.as_bytes(), &mut secret)
        .map_err(|_| "federation export signer must be a 32-byte hex secret")?;
    Ok(secret)
}

fn federation_export_binding_digest(
    declaration: &crate::config::FederationExportConfig,
    epoch: &crate::config::FederationExportEpochConfig,
    dependencies: &ExecutionRuntimeDependencies,
) -> Result<String, String> {
    let tls = match &dependencies.outbound_tls {
        Some(tls) => tls
            .qualification_fingerprint(&dependencies.signing_key)
            .map_err(|_| "invalid federation export TLS qualification")?,
        None => "system-roots".to_owned(),
    };
    let encoded = serde_json::to_vec(&(
        "acteon.federation.http.binding.v2",
        &declaration.id,
        &declaration.source_agent_id,
        &declaration.remote_origin,
        &declaration.remote_audience,
        declaration.timeout_ms,
        &declaration.internal_hosts,
        epoch,
        tls,
    ))
    .map_err(|_| "invalid federation export binding")?;
    Ok(format!("{:x}", Sha256::digest(encoded)))
}

fn federation_http_capability(
    declaration: &crate::config::FederationExportConfig,
    epoch: &crate::config::FederationExportEpochConfig,
    local_audience: &str,
) -> super::federation_http::FederationHttpCapabilityQualification {
    super::federation_http::FederationHttpCapabilityQualification {
        key_id: epoch.peer_capability.key_id.clone(),
        verifying_key: epoch.peer_capability.verifying_key.clone(),
        max_clock_skew_ms: epoch.peer_capability.max_clock_skew_ms,
        requirement: acteon_governance::federation::FederationCapabilityRequirement {
            issuer_domain: declaration.remote_audience.clone(),
            audience: local_audience.into(),
            minimum_issuer_epoch: epoch.peer_capability.minimum_issuer_epoch,
            agent_resource: epoch.grant.agent_resource.clone(),
            binding_digest: epoch.grant.binding_digest.clone(),
            skill: epoch.grant.skill.clone(),
            protocol_revision: epoch.peer_capability.protocol_revision.clone(),
            require_exact_replay: true,
            require_peer_finality: epoch.peer_capability.require_peer_finality,
            authentication_scheme: epoch.peer_capability.authentication_scheme.clone(),
        },
    }
}

fn federation_transport_for_epoch(
    declaration: &crate::config::FederationExportConfig,
    epoch: &crate::config::FederationExportEpochConfig,
    local_audience: &str,
    binding_digest: &str,
    credential: acteon_crypto::SecretString,
    dependencies: &ExecutionRuntimeDependencies,
    timeout: std::time::Duration,
) -> Result<Arc<acteon_executor::federation_transport::DurableFederationTransport>, String> {
    use acteon_executor::federation_transport::{
        DurableFederationTransport, FederationTransportDependencies,
    };
    let credential_provider: Arc<dyn super::federation_http::FederationCredentialProvider> =
        match &epoch.credential_broker {
            Some(broker) => Arc::new(
                super::federation_http::OAuth2ClientCredentialsProvider::new_trusted_with_builder(
                    super::federation_http::OAuth2ClientCredentialsInstallation {
                        revision: broker.revision.clone(),
                        token_endpoint: broker.token_endpoint.clone(),
                        client_id: broker.client_id.clone(),
                        client_secret: credential,
                        audience: broker.audience.clone(),
                        scopes: broker.scopes.clone(),
                        refresh_skew: std::time::Duration::from_millis(broker.refresh_skew_ms),
                        timeout: std::time::Duration::from_millis(broker.timeout_ms),
                        policy: acteon_http::OutboundPolicy {
                            internal_hosts: broker.internal_hosts.clone(),
                        },
                    },
                    peer_http_builder(dependencies)?,
                )
                .map_err(|_| "invalid federation credential broker")?,
            ),
            None => Arc::new(
                super::federation_http::StaticFederationCredentialProvider::new(credential)
                    .map_err(|_| "invalid federation export credential")?,
            ),
        };
    let adapter = Arc::new(
        super::ActeonFederationHttpAdapter::new_trusted_with_builder(
            binding_digest,
            "acteon-federation-http-v1",
            super::federation_http::FederationHttpAdapterInstallation {
                credential: credential_provider,
                capability: federation_http_capability(declaration, epoch, local_audience),
                clock: dependencies.clock.clone(),
                policy: acteon_http::OutboundPolicy {
                    internal_hosts: declaration.internal_hosts.clone(),
                },
                timeout,
            },
            peer_http_builder(dependencies)?,
        )
        .map_err(|_| "invalid federation export HTTP adapter")?,
    );
    DurableFederationTransport::new_trusted(
        FederationTransportDependencies {
            state: dependencies.state.clone(),
            clock: dependencies.clock.clone(),
            encryptor: dependencies.encryptor.clone(),
        },
        adapter,
        timeout,
    )
    .map(Arc::new)
    .map_err(|_| "invalid durable federation transport".into())
}

/// Reserve replay ownership only after current permits and durable root admission
/// succeed. A refused request must never poison a later authorized retry.
struct ReplayBoundAdmission<'a> {
    inner: AuthenticatedProviderAdmission<'a>,
    state: &'a dyn StateStore,
    replay: Option<(acteon_state::StateKey, String, std::time::Duration)>,
}
#[async_trait::async_trait]
impl ProviderExecutionAdmission for ReplayBoundAdmission<'_> {
    async fn admit(
        &self,
        invocation: ProviderInvocation<'_>,
    ) -> Result<ProviderExecutionAuthority, acteon_core::ActionError> {
        let authority = self.inner.admit(invocation).await?;
        if let Some((key, marker, ttl)) = &self.replay {
            let refused = || acteon_core::ActionError {
                code: "EXECUTION_REPLAY_BINDING_REFUSED".into(),
                message: "Execution replay binding unavailable or conflicting".into(),
                retryable: false,
                attempts: 0,
            };
            let claimed = self
                .state
                .check_and_set(key, marker, Some(*ttl))
                .await
                .map_err(|_| refused())?;
            if !claimed
                && self.state.get(key).await.map_err(|_| refused())?.as_deref()
                    != Some(marker.as_str())
            {
                return Err(refused());
            }
        }
        Ok(authority)
    }
    async fn admit_chain(
        &self,
        job_id: uuid::Uuid,
        action: &Action,
        entry: &str,
        definitions: &BTreeMap<String, acteon_core::ChainConfig>,
    ) -> Result<(), acteon_core::ActionError> {
        self.inner
            .admit_chain(job_id, action, entry, definitions)
            .await?;
        if let Some((key, marker, ttl)) = &self.replay {
            let denied = || acteon_core::ActionError {
                code: "EXECUTION_REPLAY_BINDING_REFUSED".into(),
                message: "Execution replay binding unavailable or conflicting".into(),
                retryable: false,
                attempts: 0,
            };
            let claimed = self
                .state
                .check_and_set(key, marker, Some(*ttl))
                .await
                .map_err(|_| denied())?;
            if !claimed
                && self.state.get(key).await.map_err(|_| denied())?.as_deref()
                    != Some(marker.as_str())
            {
                return Err(denied());
            }
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl acteon_executor::plan::engine::ChainExecutionMediator for ExecutionAuthorityRuntime {
    async fn cancel_job(
        &self,
        namespace: &str,
        tenant: &str,
        job_id: uuid::Uuid,
    ) -> Result<(), acteon_core::ActionError> {
        use acteon_executor::plan::engine::StoredChainExecution;
        let scope = self
            .scopes
            .get(&(namespace.into(), tenant.into()))
            .ok_or_else(chain_authority_error)?;
        let boundary = StoredChainExecution::new_trusted(
            scope.handoffs.clone(),
            scope.contexts.clone(),
            scope.coordinator.clone(),
            scope.prepared.catalog().clone(),
            self.mediator.clone(),
            self.clock.clone(),
        )?;
        boundary.cancel_job(namespace, tenant, job_id).await
    }
    async fn observe(
        &self,
        call: acteon_executor::plan::engine::ChainProviderCall<'_>,
    ) -> Result<Option<ActionOutcome>, acteon_core::ActionError> {
        let scope = self
            .scopes
            .get(&(call.namespace.into(), call.tenant.into()))
            .ok_or_else(chain_authority_error)?;
        let boundary = acteon_executor::plan::engine::StoredChainExecution::new_trusted(
            scope.handoffs.clone(),
            scope.contexts.clone(),
            scope.coordinator.clone(),
            scope.prepared.catalog().clone(),
            self.mediator.clone(),
            self.clock.clone(),
        )?;
        boundary.observe(call).await
    }
    async fn recover_job(
        &self,
        namespace: &str,
        tenant: &str,
        job_id: uuid::Uuid,
    ) -> Result<acteon_executor::plan::handoff::RecoveredPlanJob, acteon_core::ActionError> {
        self.recover_chain_job(namespace, tenant, job_id)
            .await
            .map_err(|_| chain_authority_error())
    }
    async fn admit(
        &self,
        call: acteon_executor::plan::engine::ChainProviderCall<'_>,
    ) -> Result<ProviderExecutionAuthority, acteon_core::ActionError> {
        use acteon_executor::plan::engine::StoredChainExecution;
        let scope = self
            .scopes
            .get(&(call.namespace.into(), call.tenant.into()))
            .ok_or_else(chain_authority_error)?;
        let boundary = StoredChainExecution::new_trusted(
            scope.handoffs.clone(),
            scope.contexts.clone(),
            scope.coordinator.clone(),
            scope.prepared.catalog().clone(),
            self.mediator.clone(),
            self.clock.clone(),
        )?;
        boundary.admit(call).await
    }
    async fn execute(
        &self,
        call: acteon_executor::plan::engine::ChainProviderCall<'_>,
    ) -> ActionOutcome {
        use acteon_executor::plan::engine::StoredChainExecution;
        let Some(scope) = self
            .scopes
            .get(&(call.namespace.into(), call.tenant.into()))
        else {
            return ActionOutcome::Failed(chain_authority_error());
        };
        let Ok(boundary) = StoredChainExecution::new_trusted(
            scope.handoffs.clone(),
            scope.contexts.clone(),
            scope.coordinator.clone(),
            scope.prepared.catalog().clone(),
            self.mediator.clone(),
            self.clock.clone(),
        ) else {
            return ActionOutcome::Failed(chain_authority_error());
        };
        boundary.execute(call).await
    }
}
fn chain_authority_error() -> acteon_core::ActionError {
    acteon_core::ActionError {
        code: "CHAIN_EXECUTION_AUTHORITY_REFUSED".into(),
        message: "Chain work has no verified execution authority".into(),
        retryable: false,
        attempts: 0,
    }
}
