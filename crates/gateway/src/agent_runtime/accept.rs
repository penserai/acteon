use super::*;

impl AgentProviderRuntime {
    /// Persist acceptance before materializing its Task projection. The accepted
    /// recipient UUID is the stable task ID, including after a lost response.
    /// Replays return original work; they do not allocate or invoke a provider.
    pub async fn accept(
        &self,
        context: &VerifiedExecutionContext,
        permits: &[PermitReference],
        message: &TaskMessage,
    ) -> Result<Task, AgentRuntimeError> {
        self.accept_with_push_configs(context, permits, message, Vec::new())
            .await
    }

    /// Persist a governed acceptance and materialize its Task together with
    /// initial callback configurations. Keeping the configurations in the
    /// immutable acceptance closes the crash window between accepting work and
    /// creating its callback cursors, including recovery and replay.
    pub async fn accept_with_push_configs(
        &self,
        context: &VerifiedExecutionContext,
        permits: &[PermitReference],
        message: &TaskMessage,
        initial_push_configs: Vec<acteon_core::TaskPushNotificationConfig>,
    ) -> Result<Task, AgentRuntimeError> {
        let action = self.prepare_message(message)?;
        let reference = context.reference()?;
        if reference.principal() != self.binding.target()
            || governed_provider_input_digest(&action)? != reference.request_digest()
        {
            return Err(AgentRuntimeError::Conflict);
        }
        let mut selected = permits.to_vec();
        selected.sort_by(|a, b| a.id.cmp(&b.id));
        let mut task = Task::new_at(
            reference.execution_id().to_string(),
            reference.namespace(),
            reference.tenant(),
            self.dependencies.clock.now(),
        );
        task.context_id.clone_from(&message.context_id);
        task.metadata.insert(GOVERNED_TASK_METADATA_KEY.into(), serde_json::json!({"execution_id":reference.execution_id(), "binding_digest":self.binding.digest()}));
        let mut initial = message.clone();
        initial.task_id = Some(task.id.clone());
        task.append_history_at(initial, self.dependencies.clock.now())
            .map_err(|_| AgentRuntimeError::Invalid)?;
        let initial_push_configs = normalize_initial_push_configs(initial_push_configs, &task)?;
        let proposed = Acceptance {
            schema: 1,
            binding_digest: self.binding.digest().into(),
            reference,
            permits: selected,
            federation_invocation: None,
            action,
            initial_task: task,
            initial_push_configs,
        };
        self.verify(&proposed).await?;
        let key = self.key(proposed.reference.execution_id());
        let existing = self.dependencies.state.get(&key).await?;
        let raw = if let Some(raw) = existing {
            raw
        } else {
            self.dependencies
                .coordinator
                .check_queued_effect_authority(
                    context,
                    permits,
                    self.bound.effect(),
                    self.dependencies.clock.as_ref(),
                )
                .await?;
            let payload = serde_json::to_string(&proposed)?;
            if payload.len() > MAX_ACCEPTANCE_BYTES {
                return Err(AgentRuntimeError::Invalid);
            }
            if self
                .dependencies
                .state
                .check_and_set(&key, &payload, None)
                .await?
            {
                payload
            } else {
                self.dependencies
                    .state
                    .get(&key)
                    .await?
                    .ok_or(AgentRuntimeError::Missing)?
            }
        };
        let original = self.decode(&raw)?;
        if original.reference != proposed.reference
            || original.permits != proposed.permits
            || governed_provider_input_digest(&original.action)?
                != governed_provider_input_digest(&proposed.action)?
            || !initial_push_configs_match(
                &original.initial_push_configs,
                &proposed.initial_push_configs,
            )?
        {
            return Err(AgentRuntimeError::Conflict);
        }
        let task = self.materialize(&original).await?;
        if !task.status.state.is_terminal() {
            return Ok(task);
        }
        Ok(self.observe(original.reference.execution_id()).await?.task)
    }

    /// Replay an existing immutable acceptance without requiring the service's
    /// former admission permits. This path cannot create work, so retained
    /// service epochs can answer exact retries after their live declaration is
    /// removed.
    pub async fn replay_acceptance(
        &self,
        context: &VerifiedExecutionContext,
        message: &TaskMessage,
        initial_push_configs: Vec<acteon_core::TaskPushNotificationConfig>,
    ) -> Result<Task, AgentRuntimeError> {
        let action = self.prepare_message(message)?;
        let reference = context.reference()?;
        if reference.principal() != self.binding.target()
            || governed_provider_input_digest(&action)? != reference.request_digest()
        {
            return Err(AgentRuntimeError::Conflict);
        }
        let key = self.key(reference.execution_id());
        let raw = self
            .dependencies
            .state
            .get(&key)
            .await?
            .ok_or(AgentRuntimeError::Missing)?;
        let original = self.decode(&raw)?;
        let normalized =
            normalize_initial_push_configs(initial_push_configs, &original.initial_task)?;
        if original.reference != reference
            || governed_provider_input_digest(&original.action)?
                != governed_provider_input_digest(&action)?
            || !initial_push_configs_match(&original.initial_push_configs, &normalized)?
        {
            return Err(AgentRuntimeError::Conflict);
        }
        let task = self.materialize(&original).await?;
        if !task.status.state.is_terminal() {
            return Ok(task);
        }
        Ok(self.observe(original.reference.execution_id()).await?.task)
    }

    /// Persist one task admitted by a current signed federation invocation.
    /// This starts no provider effect. The authenticated host must immediately
    /// call `resume_federated`; generic background recovery deliberately skips
    /// this acceptance because it cannot reauthenticate the foreign peer.
    pub async fn accept_federated(
        &self,
        invocation: &SignedFederationInvocation,
        message: &TaskMessage,
    ) -> Result<Task, AgentRuntimeError> {
        let action = self.prepare_message(message)?;
        let resource = self.binding.agent_resource();
        let reference = federated_execution_reference(
            invocation,
            resource.namespace(),
            resource.tenant(),
            self.binding.target().clone(),
            &governed_provider_input_digest(&action)?,
        )?;
        let mut task = Task::new_at(
            reference.execution_id().to_string(),
            reference.namespace(),
            reference.tenant(),
            self.dependencies.clock.now(),
        );
        task.context_id.clone_from(&message.context_id);
        task.metadata.insert(
            GOVERNED_TASK_METADATA_KEY.into(),
            serde_json::json!({"execution_id":reference.execution_id(), "binding_digest":self.binding.digest()}),
        );
        let mut initial = message.clone();
        initial.task_id = Some(task.id.clone());
        task.append_history_at(initial, self.dependencies.clock.now())
            .map_err(|_| AgentRuntimeError::Invalid)?;
        let proposed = Acceptance {
            schema: 1,
            binding_digest: self.binding.digest().into(),
            reference,
            permits: Vec::new(),
            federation_invocation: Some(invocation.clone()),
            action,
            initial_task: task,
            initial_push_configs: Vec::new(),
        };
        self.verify(&proposed).await?;
        let key = self.key(proposed.reference.execution_id());
        if let Some(raw) = self.dependencies.state.get(&key).await? {
            let original = self.decode(&raw)?;
            if original.reference != proposed.reference
                || original.federation_invocation != proposed.federation_invocation
                || governed_provider_input_digest(&original.action)?
                    != governed_provider_input_digest(&proposed.action)?
                || !original.initial_push_configs.is_empty()
            {
                return Err(AgentRuntimeError::Conflict);
            }
            return self.materialize(&original).await;
        }
        let prepared = self
            .executor
            .prepare_federated(invocation, &proposed.action, self.binding.target())
            .await?;
        if prepared != proposed.reference {
            return Err(AgentRuntimeError::Conflict);
        }
        let payload = serde_json::to_string(&proposed)?;
        if payload.len() > MAX_ACCEPTANCE_BYTES {
            return Err(AgentRuntimeError::Invalid);
        }
        let raw = if self
            .dependencies
            .state
            .check_and_set(&key, &payload, None)
            .await?
        {
            payload
        } else {
            self.dependencies
                .state
                .get(&key)
                .await?
                .ok_or(AgentRuntimeError::Missing)?
        };
        let original = self.decode(&raw)?;
        if original.reference != proposed.reference
            || original.federation_invocation != proposed.federation_invocation
            || governed_provider_input_digest(&original.action)?
                != governed_provider_input_digest(&proposed.action)?
        {
            return Err(AgentRuntimeError::Conflict);
        }
        self.materialize(&original).await
    }

    pub(super) async fn materialize(
        &self,
        accepted: &Acceptance,
    ) -> Result<Task, AgentRuntimeError> {
        let scope = TaskScope::new(accepted.reference.namespace(), accepted.reference.tenant());
        match self
            .tasks
            .create_task_with_push_configs(
                accepted.initial_task.clone(),
                accepted.initial_push_configs.clone(),
            )
            .await
        {
            Ok(task) => Ok(task),
            Err(TaskEngineError::AlreadyExists(_)) => {
                let task = self
                    .tasks
                    .get_task(&scope, &accepted.initial_task.id)
                    .await?
                    .ok_or(AgentRuntimeError::Missing)?;
                TaskEngine::validate_governed_projection(&task, &accepted.initial_task)
                    .map_err(TaskEngineError::from)?;
                Ok(task)
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Recover the immediate requester from the immutable signed acceptance.
    /// Hosts must authenticate observation before returning any task contents.
    pub async fn source_context(
        &self,
        task_id: uuid::Uuid,
    ) -> Result<VerifiedExecutionContext, AgentRuntimeError> {
        let accepted = self.load_acceptance(task_id).await?;
        let context = self
            .dependencies
            .contexts
            .recover_reference_for_observation(&accepted.reference)
            .await?;
        context
            .immediate_service_source()
            .ok_or(AgentRuntimeError::Conflict)
    }

    /// Recover the current recipient context for a host-owned tool invocation.
    /// The task ID is an opaque lookup handle, never an authority token.
    pub async fn recipient_context(
        &self,
        task_id: uuid::Uuid,
    ) -> Result<VerifiedExecutionContext, AgentRuntimeError> {
        let accepted = self.load_acceptance(task_id).await?;
        self.dependencies
            .contexts
            .recover_reference(
                &accepted.reference,
                self.dependencies.clock.now().timestamp_millis(),
            )
            .await
            .map_err(Into::into)
    }

    pub(super) async fn load_acceptance(
        &self,
        task_id: uuid::Uuid,
    ) -> Result<Acceptance, AgentRuntimeError> {
        let raw = self
            .dependencies
            .state
            .get(&self.key(task_id))
            .await?
            .ok_or(AgentRuntimeError::Missing)?;
        let accepted = self.decode(&raw)?;
        if accepted.reference.execution_id() != task_id {
            return Err(AgentRuntimeError::Conflict);
        }
        self.verify(&accepted).await?;
        Ok(accepted)
    }
}
