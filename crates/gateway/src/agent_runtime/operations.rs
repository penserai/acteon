use super::*;

impl AgentProviderRuntime {
    pub(super) async fn continuation_parent(
        &self,
        accepted: &Acceptance,
    ) -> Result<VerifiedExecutionContext, AgentRuntimeError> {
        self.dependencies
            .contexts
            .recover_reference(
                &accepted.reference,
                self.dependencies.clock.now().timestamp_millis(),
            )
            .await
            .map_err(Into::into)
    }

    pub(super) async fn completed_continuation_predecessor(
        &self,
        accepted: &Acceptance,
        task: &Task,
        previous: Option<&Continuation>,
    ) -> Result<ExecutionContextReference, AgentRuntimeError> {
        let predecessor = if let Some(record) = previous {
            let ContinuationState::Admitted { reference } = &record.state else {
                return Err(AgentRuntimeError::Conflict);
            };
            let Some(applied) = task
                .history
                .iter()
                .find(|message| message.message_id == record.response.message_id)
            else {
                return Err(AgentRuntimeError::Conflict);
            };
            if serde_json::to_value(applied)? != serde_json::to_value(&record.response)? {
                return Err(AgentRuntimeError::Conflict);
            }
            reference
        } else {
            &accepted.reference
        };
        if !self
            .executor
            .inspect(predecessor, self.binding.target())
            .await?
            .is_some_and(|receipt| {
                matches!(receipt.status, GovernedProviderStatus::Completed { .. })
            })
        {
            return Err(AgentRuntimeError::Conflict);
        }
        Ok(predecessor.clone())
    }

    pub(super) async fn register_continuation(
        &self,
        accepted: &Acceptance,
        task: &Task,
        challenge_id: &str,
        response: &TaskMessage,
    ) -> Result<Continuation, AgentRuntimeError> {
        let key = self.continuation_key(accepted.reference.execution_id());
        for _ in 0..MAX_CONTINUATION_CAS_ATTEMPTS {
            let previous = self.load_continuation_versioned(accepted).await?;
            if let Some((record, _)) = &previous
                && record.challenge_id == challenge_id
            {
                if record.response_digest != Self::message_digest(response)?
                    || serde_json::to_value(&record.response)? != serde_json::to_value(response)?
                {
                    return Err(AgentRuntimeError::Conflict);
                }
                return Ok(record.clone());
            }
            let predecessor = self
                .completed_continuation_predecessor(
                    accepted,
                    task,
                    previous.as_ref().map(|(record, _)| record),
                )
                .await?;
            let parent = self.continuation_parent(accepted).await?;
            let snapshot = self.dependencies.coordinator.snapshot().await?;
            let limits = snapshot
                .roots
                .get(&parent.execution_id().to_string())
                .ok_or(AgentRuntimeError::Conflict)?
                .limits
                .clone();
            let action = self.prepare_continuation_action(task, challenge_id, response)?;
            let proposed = Continuation {
                schema: 1,
                binding_digest: self.binding.digest().into(),
                task_id: accepted.reference.execution_id(),
                challenge_id: challenge_id.into(),
                parent: parent.reference()?,
                predecessor,
                child_handle: ExecutionContextHandle::new(),
                child_execution_id: Self::continuation_execution_id(
                    accepted.reference.execution_id(),
                    challenge_id,
                ),
                limits,
                permits: accepted.permits.clone(),
                prior_task: task.clone(),
                response_digest: Self::message_digest(response)?,
                response: response.clone(),
                action,
                state: ContinuationState::Registered,
            };
            let encoded = serde_json::to_string(&proposed)?;
            if encoded.len() > MAX_ACCEPTANCE_BYTES {
                return Err(AgentRuntimeError::Invalid);
            }
            let stored = match previous {
                None => {
                    self.dependencies
                        .state
                        .check_and_set(&key, &encoded, None)
                        .await?
                }
                Some((_, version)) => matches!(
                    self.dependencies
                        .state
                        .compare_and_swap(&key, version, &encoded, None)
                        .await?,
                    CasResult::Ok
                ),
            };
            if stored {
                return Ok(proposed);
            }
        }
        Err(AgentRuntimeError::Conflict)
    }

    pub(super) async fn admit_continuation(
        &self,
        accepted: &Acceptance,
        mut continuation: Continuation,
    ) -> Result<Continuation, AgentRuntimeError> {
        if matches!(continuation.state, ContinuationState::Admitted { .. }) {
            return Ok(continuation);
        }
        let parent = self
            .dependencies
            .contexts
            .recover_reference(
                &continuation.parent,
                self.dependencies.clock.now().timestamp_millis(),
            )
            .await?;
        let snapshot = self.dependencies.coordinator.snapshot().await?;
        if snapshot
            .roots
            .get(&parent.execution_id().to_string())
            .map(|root| &root.limits)
            != Some(&continuation.limits)
        {
            return Err(AgentRuntimeError::Conflict);
        }
        let child = self
            .dependencies
            .contexts
            .capture_child(ChildContextAdmission {
                admission_key: &format!(
                    "agent-continuation/{}/{}",
                    continuation.task_id, continuation.challenge_id
                ),
                parent: &parent,
                handle: continuation.child_handle.clone(),
                execution_id: continuation.child_execution_id,
                request_digest: governed_provider_input_digest(&continuation.action)?,
                accepted_effects: vec![self.bound.effect().clone()],
                restrictions: Vec::new(),
                permits: &continuation.permits,
                limits: continuation.limits.clone(),
                clock: self.dependencies.clock.as_ref(),
            })
            .await?;
        let reference = child.reference()?;
        let key = self.continuation_key(accepted.reference.execution_id());
        for _ in 0..MAX_CONTINUATION_CAS_ATTEMPTS {
            let (current, version) = self
                .load_continuation_versioned(accepted)
                .await?
                .ok_or(AgentRuntimeError::Missing)?;
            if current.challenge_id != continuation.challenge_id
                || current.response_digest != continuation.response_digest
            {
                return Err(AgentRuntimeError::Conflict);
            }
            if matches!(current.state, ContinuationState::Admitted { .. }) {
                return Ok(current);
            }
            continuation = current;
            continuation.state = ContinuationState::Admitted {
                reference: reference.clone(),
            };
            let encoded = serde_json::to_string(&continuation)?;
            if matches!(
                self.dependencies
                    .state
                    .compare_and_swap(&key, version, &encoded, None)
                    .await?,
                CasResult::Ok
            ) {
                return Ok(continuation);
            }
        }
        Err(AgentRuntimeError::Conflict)
    }

    pub(super) async fn recover_continuation(
        &self,
        accepted: &Acceptance,
        mut task: Task,
    ) -> Result<(Task, Option<Continuation>), AgentRuntimeError> {
        let Some((mut continuation, _)) = self.load_continuation_versioned(accepted).await? else {
            return Ok((task, None));
        };
        let scope = TaskScope::new(accepted.reference.namespace(), accepted.reference.tenant());
        if matches!(continuation.state, ContinuationState::Registered) {
            if !self
                .executor
                .inspect(&continuation.predecessor, self.binding.target())
                .await?
                .is_some_and(|receipt| {
                    matches!(receipt.status, GovernedProviderStatus::Completed { .. })
                })
            {
                return Err(AgentRuntimeError::Conflict);
            }
            let recipient = self
                .dependencies
                .contexts
                .recover_reference(
                    &accepted.reference,
                    self.dependencies.clock.now().timestamp_millis(),
                )
                .await?;
            self.dependencies
                .coordinator
                .check_queued_effect_authority(
                    &recipient,
                    &accepted.permits,
                    self.bound.effect(),
                    self.dependencies.clock.as_ref(),
                )
                .await?;
            if self
                .dependencies
                .coordinator
                .snapshot()
                .await?
                .roots
                .get(&recipient.execution_id().to_string())
                .map(|root| &root.limits)
                != Some(&continuation.limits)
            {
                return Err(AgentRuntimeError::Conflict);
            }
            if task.status.state == TaskState::InputRequired
                && task.pending_approval_id.as_deref() != Some(continuation.challenge_id.as_str())
            {
                return Err(AgentRuntimeError::Conflict);
            }
            if !matches!(
                task.status.state,
                TaskState::InputRequired | TaskState::Working
            ) {
                return Err(AgentRuntimeError::Conflict);
            }
            let source = recipient
                .immediate_service_source()
                .ok_or(AgentRuntimeError::Conflict)?
                .principal()
                .id()
                .to_owned();
            task = self
                .tasks
                .resolve_input(
                    &scope,
                    &task.id,
                    &continuation.challenge_id,
                    continuation.response.clone(),
                    source,
                )
                .await?
                .0;
        }
        let applied = task
            .history
            .iter()
            .find(|message| message.message_id == continuation.response.message_id)
            .ok_or(AgentRuntimeError::Conflict)?;
        if task.status.state != TaskState::Working
            || serde_json::to_value(applied)? != serde_json::to_value(&continuation.response)?
        {
            return Err(AgentRuntimeError::Conflict);
        }
        continuation = self.admit_continuation(accepted, continuation).await?;
        Ok((task, Some(continuation)))
    }

    /// Consume one exact `InputRequired` response from the authenticated original
    /// source and run a separately governed provider continuation. Intent is
    /// durable before the task leaves its paused state, so the recovery driver can
    /// finish admission and execution after a lost request or process restart.
    pub async fn continue_input(
        &self,
        task_id: uuid::Uuid,
        challenge_id: &str,
        response: &TaskMessage,
        requester: &VerifiedExecutionContext,
    ) -> Result<AgentTaskReceipt, AgentRuntimeError> {
        let accepted = self.load_acceptance(task_id).await?;
        let recipient = self
            .dependencies
            .contexts
            .recover_reference_for_observation(&accepted.reference)
            .await?;
        let source = recipient
            .immediate_service_source()
            .ok_or(AgentRuntimeError::Conflict)?;
        if source.reference()? != requester.reference()? {
            return Err(AgentRuntimeError::Conflict);
        }
        let task = self.materialize(&accepted).await?;
        if let Some((existing, _)) = self.load_continuation_versioned(&accepted).await?
            && existing.challenge_id == challenge_id
        {
            if existing.response_digest != Self::message_digest(response)?
                || serde_json::to_value(&existing.response)? != serde_json::to_value(response)?
            {
                return Err(AgentRuntimeError::Conflict);
            }
            return Box::pin(self.resume(task_id)).await;
        }
        if task.status.state != TaskState::InputRequired
            || task.pending_approval_id.as_deref() != Some(challenge_id)
        {
            return Err(AgentRuntimeError::Conflict);
        }
        self.register_continuation(&accepted, &task, challenge_id, response)
            .await?;
        Box::pin(self.resume(task_id)).await
    }

    /// Open an authorization challenge using a complete host-issued policy.
    /// The caller must authenticate the bound recipient before invoking this
    /// method; no verifier or authority fields are accepted from model output.
    pub async fn pause_for_authorization(
        &self,
        task_id: uuid::Uuid,
        requirement: TaskAuthorizationRequirement,
        reason: Option<String>,
        ttl: std::time::Duration,
    ) -> Result<Task, AgentRuntimeError> {
        let accepted = self.load_acceptance(task_id).await?;
        let recipient = self.recipient_context(task_id).await?;
        if requirement.recipient != *recipient.principal() {
            return Err(AgentRuntimeError::Conflict);
        }
        self.dependencies
            .coordinator
            .recheck_existing_effect_authority(
                &recipient,
                &accepted.permits,
                self.bound.effect(),
                self.dependencies.clock.as_ref(),
            )
            .await?;
        let scope = TaskScope::new(accepted.reference.namespace(), accepted.reference.tenant());
        Ok(self
            .tasks
            .pause_for_authorization(&scope, &task_id.to_string(), requirement, reason, Some(ttl))
            .await?
            .0)
    }

    /// Resolve one exact challenge for the authenticated original requester.
    pub async fn resolve_authorization(
        &self,
        task_id: uuid::Uuid,
        challenge_id: &str,
        requester: &VerifiedExecutionContext,
        verifier: &dyn TaskAuthorizationVerifier,
    ) -> Result<Task, AgentRuntimeError> {
        let accepted = self.load_acceptance(task_id).await?;
        let recipient = self
            .dependencies
            .contexts
            .recover_reference_for_observation(&accepted.reference)
            .await?;
        let source = recipient
            .immediate_service_source()
            .ok_or(AgentRuntimeError::Conflict)?;
        if source.reference()? != requester.reference()? {
            return Err(AgentRuntimeError::Conflict);
        }
        let current_recipient = self.recipient_context(task_id).await?;
        self.dependencies
            .coordinator
            .recheck_existing_effect_authority(
                &current_recipient,
                &accepted.permits,
                self.bound.effect(),
                self.dependencies.clock.as_ref(),
            )
            .await?;
        let scope = TaskScope::new(accepted.reference.namespace(), accepted.reference.tenant());
        Ok(self
            .tasks
            .resolve_authorization(&scope, &task_id.to_string(), challenge_id, verifier)
            .await?
            .0)
    }

    /// Restrict this accepted recipient subtree using its original signed source.
    /// Trusted hosts must authenticate the current requester before calling this.
    /// This does not settle attempts, refund budgets, release capacity, or assert
    /// that an already delivered provider effect has been cancelled.
    pub async fn stop(
        &self,
        task_id: uuid::Uuid,
        requester: &VerifiedExecutionContext,
    ) -> Result<AgentTaskStopReceipt, AgentRuntimeError> {
        let accepted = self.load_acceptance(task_id).await?;
        let recipient = self
            .dependencies
            .contexts
            .recover_reference_for_observation(&accepted.reference)
            .await?;
        let source = recipient
            .immediate_service_source()
            .ok_or(AgentRuntimeError::Conflict)?;
        if source.reference()? != requester.reference()? {
            return Err(AgentRuntimeError::Conflict);
        }
        self.dependencies
            .coordinator
            .change(
                &format!("agent-service-stop:{task_id}"),
                AuthorityChange::CancelExecution {
                    execution_id: task_id.to_string(),
                },
                source.principal().id(),
                "original requester stopped future agent-service starts",
            )
            .await?;
        let provider_abort = self
            .executor
            .abort_restricted(&accepted.reference, recipient.principal())
            .await?
            .map(|receipt| receipt.abort);
        let mut observed = self.observe(task_id).await?;
        // Once the coordinator fence is durable, the absence of an execution
        // record proves that this accepted operation cannot start. Project the
        // protocol Task as Canceled. Existing or uncertain attempts remain in
        // their observed state until qualified finality proves no effect.
        if observed.execution.is_none() && !observed.task.status.state.is_terminal() {
            let scope = TaskScope::new(accepted.reference.namespace(), accepted.reference.tenant());
            if let Ok(task) = self
                .tasks
                .transition_task(&scope, &task_id.to_string(), TaskState::Canceled, None)
                .await
            {
                observed.task = task;
            } else {
                // A competing identical stop may have won the Task CAS.
                // Re-read through the governed invariant and accept only
                // its confirmed canceled projection.
                observed = self.observe(task_id).await?;
                if observed.task.status.state != TaskState::Canceled {
                    return Err(AgentRuntimeError::Conflict);
                }
            }
        }
        Ok(AgentTaskStopReceipt {
            cancellation_confirmed: observed.task.status.state == TaskState::Canceled,
            task: observed.task,
            future_starts_blocked: observed.future_starts_blocked,
            provider_abort,
        })
    }

    pub(super) async fn future_starts_blocked(
        &self,
        accepted: &Acceptance,
    ) -> Result<bool, AgentRuntimeError> {
        let snapshot = self.dependencies.coordinator.snapshot().await?;
        let root_id = if let Some(signed) = &accepted.federation_invocation {
            let invocation = signed.invocation()?;
            snapshot
                .federation_imports
                .get(&invocation.import.id)
                .filter(|record| record.envelope_digest == invocation.import.envelope_digest)
                .ok_or(AgentRuntimeError::Conflict)?
                .root_id
                .clone()
        } else {
            accepted.reference.execution_id().to_string()
        };
        let root = snapshot
            .roots
            .get(&root_id)
            .ok_or(AgentRuntimeError::Conflict)?;
        Ok(root.cancelled)
    }

    pub(super) async fn execution_future_starts_blocked(
        &self,
        execution_id: &str,
    ) -> Result<bool, AgentRuntimeError> {
        let snapshot = self.dependencies.coordinator.snapshot().await?;
        let root_id = if snapshot.roots.contains_key(execution_id) {
            execution_id
        } else {
            snapshot
                .starts
                .values()
                .find(|start| {
                    start
                        .operation_evidence
                        .as_ref()
                        .is_some_and(|seal| seal.id == execution_id)
                })
                .and_then(|start| start.reservation.as_ref())
                .map(|reservation| reservation.root_id.as_str())
                .ok_or(AgentRuntimeError::Conflict)?
        };
        Ok(snapshot
            .roots
            .get(root_id)
            .ok_or(AgentRuntimeError::Conflict)?
            .cancelled)
    }

    /// Read and repair evidence without invoking a provider or reserving capacity.
    /// Current revocation can deny a start without hiding already accepted work.
    pub async fn observe(
        &self,
        task_id: uuid::Uuid,
    ) -> Result<AgentTaskReceipt, AgentRuntimeError> {
        let accepted = self.load_acceptance(task_id).await?;
        let scope = TaskScope::new(accepted.reference.namespace(), accepted.reference.tenant());
        let task = self.materialize(&accepted).await?;
        let continuation = self.load_continuation_versioned(&accepted).await?;
        let continuation_pending = continuation
            .as_ref()
            .is_some_and(|(record, _)| matches!(record.state, ContinuationState::Registered));
        let current = match continuation.as_ref().map(|(record, _)| record) {
            Some(Continuation {
                state: ContinuationState::Admitted { reference },
                action,
                ..
            }) => Some(CurrentOperation { reference, action }),
            Some(Continuation {
                state: ContinuationState::Registered,
                ..
            }) => None,
            None => Some(CurrentOperation {
                reference: &accepted.reference,
                action: &accepted.action,
            }),
        };
        let execution = match current {
            Some(current) => {
                self.executor
                    .inspect(current.reference, self.binding.target())
                    .await?
            }
            None => None,
        };
        let future_starts_blocked = self.future_starts_blocked(&accepted).await?;
        if task.status.state.is_terminal()
            && !(task.status.state == TaskState::Canceled
                && execution.is_none()
                && future_starts_blocked)
            && !execution.as_ref().is_some_and(|receipt| {
                matches!(&receipt.status,
                GovernedProviderStatus::Completed { outcome }
                    if task.status.state == terminal_state(outcome, future_starts_blocked))
            })
        {
            return Err(AgentRuntimeError::Conflict);
        }
        match execution {
            Some(execution) => {
                self.project_execution(&scope, &accepted.initial_task, task, execution)
                    .await
            }
            None if task.status.state.is_terminal()
                && !(task.status.state == TaskState::Canceled && future_starts_blocked) =>
            {
                Err(AgentRuntimeError::Conflict)
            }
            None => Ok(AgentTaskReceipt {
                task,
                execution: None,
                future_starts_blocked,
                continuation_pending,
            }),
        }
    }

    /// Routing hint for a trusted recovery driver. Full qualification is repeated
    /// by observation/resume before any projection or provider operation.
    pub fn acceptance_task_id(&self, raw: &str) -> Result<uuid::Uuid, AgentRuntimeError> {
        let accepted = self.decode(raw)?;
        Ok(accepted.reference.execution_id())
    }

    #[must_use]
    pub fn binding_digest(&self) -> &str {
        self.binding.digest()
    }

    /// Stable task identifier for an exact signed foreign message. Correlation
    /// alone grants no observation or execution authority.
    pub fn federated_task_id(
        &self,
        invocation: &SignedFederationInvocation,
        message: &TaskMessage,
    ) -> Result<uuid::Uuid, AgentRuntimeError> {
        let action = self.prepare_message(message)?;
        let signed = invocation.invocation().map_err(AgentRuntimeError::from)?;
        if serde_json::to_value(&signed.message)? != serde_json::to_value(message)? {
            return Err(AgentRuntimeError::Conflict);
        }
        let resource = self.binding.agent_resource();
        Ok(federated_execution_reference(
            invocation,
            resource.namespace(),
            resource.tenant(),
            self.binding.target().clone(),
            &governed_provider_input_digest(&action)?,
        )?
        .execution_id())
    }

    /// Resume only under the same signed intent supplied by a freshly
    /// authenticated federation request. This is never called by the generic
    /// recovery driver.
    pub async fn resume_federated(
        &self,
        task_id: uuid::Uuid,
        invocation: &SignedFederationInvocation,
    ) -> Result<AgentTaskReceipt, AgentRuntimeError> {
        let accepted = self.load_acceptance(task_id).await?;
        if accepted.federation_invocation.as_ref() != Some(invocation)
            || self.load_continuation_versioned(&accepted).await?.is_some()
        {
            return Err(AgentRuntimeError::Conflict);
        }
        let scope = TaskScope::new(accepted.reference.namespace(), accepted.reference.tenant());
        let mut task = self.materialize(&accepted).await?;
        let previous = self
            .executor
            .inspect(&accepted.reference, self.binding.target())
            .await?;
        if task.status.state.is_terminal() {
            let execution = previous.ok_or(AgentRuntimeError::Conflict)?;
            return self
                .project_execution(&scope, &accepted.initial_task, task, execution)
                .await;
        }
        if !matches!(task.status.state, TaskState::Submitted | TaskState::Working) {
            return Err(AgentRuntimeError::Conflict);
        }
        if task.status.state == TaskState::Submitted {
            task = self
                .tasks
                .start_governed_task(&scope, &accepted.initial_task)
                .await?;
        }
        let execution = match previous {
            Some(receipt)
                if matches!(
                    receipt.status,
                    GovernedProviderStatus::Completed { .. }
                        | GovernedProviderStatus::InFlight { .. }
                        | GovernedProviderStatus::ReconciliationRequired { .. }
                ) =>
            {
                receipt
            }
            _ => {
                self.executor
                    .execute_federated(invocation, &accepted.action, self.binding.target())
                    .await?
            }
        };
        self.project_execution(&scope, &accepted.initial_task, task, execution)
            .await
    }

    /// Recover original accepted work. Provider execution retains its existing
    /// immutable operation/attempt journal and coordinator start checkpoint.
    #[allow(clippy::too_many_lines)]
    pub async fn resume(&self, task_id: uuid::Uuid) -> Result<AgentTaskReceipt, AgentRuntimeError> {
        let accepted = self.load_acceptance(task_id).await?;
        if accepted.federation_invocation.is_some() {
            return Err(AgentRuntimeError::Invalid);
        }
        let scope = TaskScope::new(accepted.reference.namespace(), accepted.reference.tenant());
        let mut task = self.materialize(&accepted).await?;
        let mut continuation = self
            .load_continuation_versioned(&accepted)
            .await?
            .map(|(record, _)| record);
        if continuation.is_some() && !task.status.state.is_terminal() {
            (task, continuation) = Box::pin(self.recover_continuation(&accepted, task)).await?;
        }
        let current = match continuation.as_ref() {
            Some(Continuation {
                state: ContinuationState::Admitted { reference },
                action,
                ..
            }) => CurrentOperation { reference, action },
            Some(Continuation {
                state: ContinuationState::Registered,
                ..
            }) => return Err(AgentRuntimeError::Conflict),
            None => CurrentOperation {
                reference: &accepted.reference,
                action: &accepted.action,
            },
        };
        let previous = self
            .executor
            .inspect(current.reference, self.binding.target())
            .await?;
        // Terminal/paused Task projections do not authorize additional work.
        let future_starts_blocked = self.future_starts_blocked(&accepted).await?;
        if task.status.state != TaskState::Submitted && task.status.state != TaskState::Working {
            if task.status.state.is_terminal()
                && !(task.status.state == TaskState::Canceled
                    && previous.is_none()
                    && future_starts_blocked)
                && !previous.as_ref().is_some_and(|r| match &r.status {
                    GovernedProviderStatus::Completed { outcome } => {
                        task.status.state == terminal_state(outcome, future_starts_blocked)
                    }
                    _ => false,
                })
            {
                return Err(AgentRuntimeError::Conflict);
            }
            return match previous {
                Some(execution) if task.status.state.is_terminal() => {
                    self.project_execution(&scope, &accepted.initial_task, task, execution)
                        .await
                }
                execution => Ok(AgentTaskReceipt {
                    task,
                    execution,
                    future_starts_blocked: self.future_starts_blocked(&accepted).await?,
                    continuation_pending: false,
                }),
            };
        }
        if task.status.state == TaskState::Submitted {
            task = self
                .tasks
                .start_governed_task(&scope, &accepted.initial_task)
                .await?;
        }
        if task.status.state.is_terminal() {
            let latest = self
                .executor
                .inspect(current.reference, self.binding.target())
                .await?;
            let confirmed_local_cancel = task.status.state == TaskState::Canceled
                && latest.is_none()
                && future_starts_blocked;
            let matching_completion = latest.as_ref().is_some_and(|r| match &r.status {
                GovernedProviderStatus::Completed { outcome } => {
                    task.status.state == terminal_state(outcome, future_starts_blocked)
                }
                _ => false,
            });
            if !confirmed_local_cancel && !matching_completion {
                return Err(AgentRuntimeError::Conflict);
            }
            if latest.is_none() {
                return Ok(AgentTaskReceipt {
                    task,
                    execution: None,
                    future_starts_blocked,
                    continuation_pending: false,
                });
            }
            return self
                .project_execution(
                    &scope,
                    &accepted.initial_task,
                    task,
                    latest.ok_or(AgentRuntimeError::Conflict)?,
                )
                .await;
        }
        let execution = match previous {
            Some(receipt)
                if matches!(
                    receipt.status,
                    GovernedProviderStatus::Completed { .. }
                        | GovernedProviderStatus::InFlight { .. }
                        | GovernedProviderStatus::ReconciliationRequired { .. }
                ) =>
            {
                receipt
            }
            _ => {
                self.executor
                    .execute(
                        current.reference,
                        &accepted.permits,
                        current.action,
                        self.binding.target(),
                    )
                    .await?
            }
        };
        self.project_execution(&scope, &accepted.initial_task, task, execution)
            .await
    }

    pub(super) async fn project_execution(
        &self,
        scope: &TaskScope,
        expected: &Task,
        mut task: Task,
        execution: GovernedProviderReceipt,
    ) -> Result<AgentTaskReceipt, AgentRuntimeError> {
        if let GovernedProviderStatus::Completed { outcome } = &execution.status {
            // A host pause can race with the provider response. The completed
            // predecessor is required evidence for a governed continuation,
            // but it must not erase the active challenge before the exact
            // source response is durably registered.
            if matches!(
                task.status.state,
                TaskState::InputRequired | TaskState::AuthRequired
            ) && task.pending_approval_id.is_some()
            {
                return Ok(AgentTaskReceipt {
                    task,
                    execution: Some(execution),
                    future_starts_blocked: self
                        .execution_future_starts_blocked(&expected.id)
                        .await?,
                    continuation_pending: false,
                });
            }
            let value = serde_json::to_value(outcome)?;
            let inline =
                serde_json::to_vec(&value)?.len() <= acteon_core::bus_task::MAX_PART_DATA_BYTES;
            let result = if inline {
                value
            } else {
                serde_json::json!({"execution_id":expected.id,"result_in_governed_history":true})
            };
            let future_starts_blocked = self.execution_future_starts_blocked(&expected.id).await?;
            let next = terminal_state(outcome, future_starts_blocked);
            let artifact = Artifact::new("governed-result", vec![TaskPart::data(result)]);
            if task.status.state == next
                && task.artifacts.len() == 1
                && serde_json::to_value(&task.artifacts[0])? == serde_json::to_value(&artifact)?
            {
                return Ok(AgentTaskReceipt {
                    task,
                    execution: Some(execution),
                    future_starts_blocked: self
                        .execution_future_starts_blocked(&expected.id)
                        .await?,
                    continuation_pending: false,
                });
            }
            task = self
                .tasks
                .project_governed_result(scope, expected, next, artifact)
                .await?;
        }
        Ok(AgentTaskReceipt {
            task,
            execution: Some(execution),
            future_starts_blocked: self.execution_future_starts_blocked(&expected.id).await?,
            continuation_pending: false,
        })
    }
}

fn terminal_state(outcome: &ActionOutcome, cancellation_requested: bool) -> TaskState {
    match outcome {
        ActionOutcome::Executed(_) => TaskState::Completed,
        ActionOutcome::Failed(error)
            if cancellation_requested && error.code == "RECONCILED_NO_EFFECT" =>
        {
            TaskState::Canceled
        }
        _ => TaskState::Failed,
    }
}
