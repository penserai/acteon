//! Inbound agent-service acceptance (`accept_agent_service`) and its helpers.
use sha2::{Digest, Sha256};

use acteon_executor::governed::governed_provider_input_digest;
use acteon_governance::{
    AuthorityStamp,
    context::{
        ContextBinding, DelegatedContextAdmission, DelegatingRootAdmission, ExecutionContextHandle,
        RootContextAdmission, VerifiedExecutionContext,
    },
    delegation_policy::DelegationGrantReference,
};

use super::{
    AgentServiceAcceptance, AgentServiceError, AgentServiceRequest, ExecutionAuthorityRuntime,
    InstalledScope, PreparedAgentService, ScopedCredentialBinding, grant_reference,
    materialize_initial_push_configs, service_key,
};
use crate::execution_authority::agent_services::AgentServiceGrantDeclaration;

impl ExecutionAuthorityRuntime {
    /// Persist bounded service work. Every actual provider call still uses the
    /// governed executor; acceptance is not an effect-start reservation.
    pub async fn accept_agent_service(
        &self,
        request: AgentServiceRequest<'_>,
    ) -> Result<AgentServiceAcceptance, AgentServiceError> {
        let scope = self
            .scopes
            .get(&(request.namespace.into(), request.tenant.into()))
            .ok_or(AgentServiceError::NotFound)?;
        request
            .authentication
            .verify_authentication_current()
            .await
            .map_err(|e| AgentServiceError::authentication(&e))?;
        let source = request
            .authentication
            .scope(request.namespace, request.tenant)
            .map_err(|_| AgentServiceError::Forbidden)?;
        let actor = source.authentication_source().principal();
        if let Some(replayed) =
            Box::pin(self.replay_accepted_agent_service(scope, &request, &source)).await?
        {
            return Ok(replayed);
        }
        let stamp = scope
            .prepared
            .verify_authenticated_scope_typed(
                &source,
                &scope.coordinator,
                self.clock.now().timestamp_millis(),
            )
            .await?;
        let (_, agent, runtime) =
            self.service(request.namespace, request.tenant, request.agent_id)?;
        let declared = Self::verify_qualified_grant(scope, agent, actor).await?;
        let action = runtime
            .prepare_message(request.message)
            .map_err(|_| AgentServiceError::Invalid)?;
        let provider_digest =
            governed_provider_input_digest(&action).map_err(|_| AgentServiceError::Invalid)?;
        let source_digest = format!(
            "{:x}",
            Sha256::digest(
                serde_json::to_vec(&serde_json::json!({
                    "domain": "acteon.agent-service-input.v1",
                    "binding": agent.binding.digest(),
                    "input": provider_digest,
                }))
                .map_err(|_| AgentServiceError::Invalid)?
            )
        );
        let binding = self
            .authenticate_agent_recipient(scope, agent, request.auth_provider)
            .await?;
        let parent = self
            .resolve_or_admit_parent_context(
                scope,
                &request,
                &source,
                agent,
                declared,
                stamp,
                source_digest,
            )
            .await?;
        let child = self
            .admit_delegated_recipient_context(
                scope,
                &request,
                agent,
                declared,
                &parent,
                &binding,
                provider_digest,
            )
            .await?;
        let initial_push_configs = materialize_initial_push_configs(
            &request,
            child.execution_id(),
            request.namespace,
            request.tenant,
            self.clock.now(),
        );
        let task = runtime
            .accept_with_push_configs(
                &child,
                &agent.declaration.recipient_permits,
                request.message,
                initial_push_configs,
            )
            .await
            .map_err(AgentServiceError::from)?;
        self.accepted_service_snapshot(
            request.namespace,
            request.tenant,
            child.execution_id(),
            &task,
            parent
                .reference()
                .map_err(|_| AgentServiceError::Unavailable)?,
        )
        .await
    }

    async fn verify_qualified_grant<'a>(
        scope: &InstalledScope,
        agent: &'a PreparedAgentService,
        actor: &acteon_core::PrincipalIdentity,
    ) -> Result<&'a AgentServiceGrantDeclaration, AgentServiceError> {
        let qualification = Self::registry_qualification(agent);
        let snapshot = scope
            .coordinator
            .snapshot()
            .await
            .map_err(AgentServiceError::from)?;
        let current = snapshot
            .agent_registry
            .get(qualification.agent.id())
            .ok_or(AgentServiceError::Unavailable)?;
        if current.retired || current.qualification != qualification {
            return Err(AgentServiceError::Forbidden);
        }
        agent
            .declaration
            .grants
            .iter()
            .find(|grant| &grant.source == actor)
            .ok_or(AgentServiceError::Forbidden)
    }

    fn resolve_onward_grants(
        scope: &InstalledScope,
        agent: &PreparedAgentService,
    ) -> Result<Vec<DelegationGrantReference>, AgentServiceError> {
        agent
            .declaration
            .onward_agents
            .iter()
            .map(|target_id| {
                scope
                    .prepared
                    .agents
                    .get(target_id)
                    .and_then(|target| {
                        target
                            .declaration
                            .grants
                            .iter()
                            .find(|grant| grant.source == agent.declaration.principal)
                    })
                    .map(grant_reference)
                    .ok_or(AgentServiceError::Unavailable)
            })
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
    async fn resolve_or_admit_parent_context(
        &self,
        scope: &InstalledScope,
        request: &AgentServiceRequest<'_>,
        source: &ScopedCredentialBinding,
        agent: &PreparedAgentService,
        declared: &AgentServiceGrantDeclaration,
        stamp: AuthorityStamp,
        source_digest: String,
    ) -> Result<VerifiedExecutionContext, AgentServiceError> {
        let actor = source.authentication_source().principal();
        if let Some(parent) = &request.parent {
            let context = scope
                .contexts
                .recover_reference_for_observation(parent.context)
                .await
                .map_err(AgentServiceError::from)?;
            if context.principal() != actor
                || context.credential_authority() != Some(source.credential_reference())
            {
                return Err(AgentServiceError::Forbidden);
            }
            return Ok(context);
        }
        let mut admission = RootContextAdmission {
            handle: ExecutionContextHandle::new(),
            binding: ContextBinding {
                execution_id: uuid::Uuid::new_v4(),
                principal: actor.clone(),
                request_digest: source_digest,
            },
            credential_id: source.credential_reference().id.clone(),
            auth_method: source.authentication_source().auth_method().into(),
            accepted_ceiling_revision: String::new(),
            accepted_effects: vec![agent.binding.ingress_effect().clone()],
            deadline_ms: self
                .service_deadline(scope, declared)
                .map_err(|_| AgentServiceError::Unavailable)?,
            evaluated_authority: stamp,
        };
        let limits = scope
            .coordinator
            .attenuate_permitted_root_limits(
                &admission,
                &declared.source_permits,
                self.service_limits(scope, declared)
                    .map_err(|_| AgentServiceError::Unavailable)?,
                self.clock.now().timestamp_millis(),
            )
            .await
            .map_err(AgentServiceError::from)?;
        admission.deadline_ms = limits.deadline_ms;
        let representation = scope
            .coordinator
            .evaluate_permit_representation(
                acteon_governance::workforce::WorkforcePermitAdmission {
                    permits: &declared.source_permits,
                    initiator: actor,
                    job_class: &agent.declaration.skill,
                    admission: &admission,
                    limits: &limits,
                    clock: self.clock.as_ref(),
                },
            )
            .await
            .map_err(AgentServiceError::from)?;
        let key = service_key(
            "root",
            &[actor.id(), request.agent_id, &request.message.message_id],
        );
        scope
            .contexts
            .capture_delegating_root(DelegatingRootAdmission {
                admission_key: &key,
                admission,
                permits: &declared.source_permits,
                credential: source.credential_reference().clone(),
                representation: representation.as_ref(),
                grants: vec![grant_reference(declared)],
                limits,
                clock: self.clock.as_ref(),
            })
            .await
            .map_err(AgentServiceError::from)
    }

    #[allow(clippy::too_many_arguments)]
    async fn admit_delegated_recipient_context(
        &self,
        scope: &InstalledScope,
        request: &AgentServiceRequest<'_>,
        agent: &PreparedAgentService,
        declared: &AgentServiceGrantDeclaration,
        parent: &VerifiedExecutionContext,
        binding: &ScopedCredentialBinding,
        provider_digest: String,
    ) -> Result<VerifiedExecutionContext, AgentServiceError> {
        let stamp = scope
            .prepared
            .verify_authenticated_scope_typed(
                binding,
                &scope.coordinator,
                self.clock.now().timestamp_millis(),
            )
            .await?;
        let mut admission = RootContextAdmission {
            handle: ExecutionContextHandle::new(),
            binding: ContextBinding {
                execution_id: uuid::Uuid::new_v4(),
                principal: agent.declaration.principal.clone(),
                request_digest: provider_digest,
            },
            credential_id: binding.credential_reference().id.clone(),
            auth_method: binding.authentication_source().auth_method().into(),
            accepted_ceiling_revision: String::new(),
            accepted_effects: agent
                .binding
                .service_plan()
                .ok_or(AgentServiceError::Unavailable)?
                .direct_effects()
                .to_vec(),
            deadline_ms: self
                .service_deadline(scope, declared)
                .map_err(|_| AgentServiceError::Unavailable)?,
            evaluated_authority: stamp,
        };
        let parent_limits = scope
            .coordinator
            .snapshot()
            .await
            .map_err(AgentServiceError::from)?
            .roots
            .get(&parent.execution_id().to_string())
            .ok_or(AgentServiceError::Conflict)?
            .limits
            .clone();
        let mut limits = self
            .service_limits(scope, declared)
            .map_err(|_| AgentServiceError::Unavailable)?;
        limits.max_units = limits.max_units.min(parent_limits.max_units);
        limits.max_concurrent = limits.max_concurrent.min(parent_limits.max_concurrent);
        limits.deadline_ms = limits.deadline_ms.min(parent_limits.deadline_ms);
        admission.deadline_ms = limits.deadline_ms;
        let representation = scope
            .coordinator
            .evaluate_permit_representation(
                acteon_governance::workforce::WorkforcePermitAdmission {
                    permits: &agent.declaration.recipient_permits,
                    initiator: parent.principal(),
                    job_class: agent.bound.action_type(),
                    admission: &admission,
                    limits: &limits,
                    clock: self.clock.as_ref(),
                },
            )
            .await
            .map_err(AgentServiceError::from)?;
        let key = service_key(
            "recipient",
            &[
                &parent.execution_id().to_string(),
                request.agent_id,
                &request.message.message_id,
            ],
        );
        let source_permits = request
            .parent
            .as_ref()
            .map_or(declared.source_permits.as_slice(), |p| p.permits);
        let onward_grants = Self::resolve_onward_grants(scope, agent)?;
        scope
            .contexts
            .capture_delegated_child(DelegatedContextAdmission {
                admission_key: &key,
                parent,
                parent_permits: source_permits,
                grant: grant_reference(declared),
                binding_digest: agent.binding.digest(),
                recipient: admission,
                recipient_permits: &agent.declaration.recipient_permits,
                credential: binding.credential_reference().clone(),
                representation: representation.as_ref(),
                intent_effects: agent
                    .binding
                    .service_plan()
                    .ok_or(AgentServiceError::Unavailable)?
                    .intent()
                    .to_vec(),
                onward_grants,
                limits,
                clock: self.clock.as_ref(),
            })
            .await
            .map_err(AgentServiceError::from)
    }
}
