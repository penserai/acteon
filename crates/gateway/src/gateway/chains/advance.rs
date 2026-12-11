use std::time::Duration;

use tracing::{debug, info, instrument, warn};

use acteon_core::chain::WaitState;
use acteon_core::{
    Action, ActionId, ActionOutcome, ChainState, ChainStatus, StepKind, StepResult, StreamEvent,
    StreamEventType,
};
use acteon_state::{KeyKind, StateKey};

use crate::error::GatewayError;
use crate::gateway::DispatchOrigin;

use super::advance_outcome::{OutcomeDisposition, StepOutcomeContext};
use super::{
    CHAIN_ANCESTRY_LABEL, CHAIN_PARENT_ID_LABEL, CHAIN_PARENT_STEP_LABEL, CHAIN_ROOT_ACTION_LABEL,
    Gateway, chain_dispatch_failure, gateway_error_is_retryable, normalize_chain_dispatch_outcome,
};

struct AdvanceStepCtx<'a> {
    namespace: &'a str,
    tenant: &'a str,
    chain_id: &'a str,
    chain_key: &'a StateKey,
    pending_key: &'a StateKey,
    step_idx: usize,
    step_config: &'a acteon_core::ChainStepConfig,
    chain_config: &'a acteon_core::ChainConfig,
    step_index_map: &'a std::collections::HashMap<String, usize>,
}

impl Gateway {
    /// Advance a chain execution by running the next pending step.
    ///
    /// This method is called by the background processor to resume chain
    /// execution after the initial dispatch or a crash.
    #[instrument(name = "gateway.advance_chain", skip(self), fields(%namespace, %tenant, %chain_id))]
    pub async fn advance_chain(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
    ) -> Result<(), GatewayError> {
        let chain_key = StateKey::new(namespace, tenant, KeyKind::Chain, chain_id);

        // Acquire a lock to prevent concurrent advancement.
        let lock_name = format!("chain:{chain_id}");
        let guard = self
            .lock
            .acquire(&lock_name, Duration::from_secs(60), Duration::from_secs(5))
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;

        // Load current chain state.
        let mut chain_state = self
            .get_chain_status(namespace, tenant, chain_id)
            .await?
            .ok_or_else(|| {
                GatewayError::ChainError(format!("chain state not found: {chain_id}"))
            })?;

        // Remove from the ready index to prevent double-scheduling.
        let pending_key = StateKey::new(namespace, tenant, KeyKind::PendingChains, chain_id);
        self.state.remove_chain_ready_index(&pending_key).await?;

        // Check if chain is still active (running or paused on a wait).
        if !chain_state.status.is_active() {
            return Self::release_chain_lock(guard).await;
        }

        // Check timeout.
        if let Some(expires_at) = chain_state.expires_at
            && self.clock.now() >= expires_at
            && chain_state.status != ChainStatus::WaitingProvider
        {
            self.fail_timed_out_chain(namespace, tenant, chain_id, &chain_key, &mut chain_state)
                .await?;
            return Self::release_chain_lock(guard).await;
        }

        // Resolve the definition pinned at execution start so editing a chain
        // never changes in-flight executions.
        let chain_config = self
            .resolve_pinned_chain_config(namespace, tenant, chain_id, &chain_state)
            .await?;
        let step_index_map = chain_config.step_index_map();
        let step_idx = chain_state.current_step;

        if step_idx >= chain_config.steps.len() || step_idx >= chain_state.step_results.len() {
            self.fail_chain_definition_changed(
                namespace,
                tenant,
                chain_id,
                &chain_key,
                step_idx,
                &chain_config,
                &mut chain_state,
            )
            .await?;
            return Self::release_chain_lock(guard).await;
        }

        let ctx = AdvanceStepCtx {
            namespace,
            tenant,
            chain_id,
            chain_key: &chain_key,
            pending_key: &pending_key,
            step_idx,
            step_config: &chain_config.steps[step_idx],
            chain_config: &chain_config,
            step_index_map: &step_index_map,
        };

        // Exhaustive step-kind dispatch. The wait-style kinds park or resume
        // the chain and consume `guard`; only `Provider` and `Dispatch` return
        // `Some(guard)` to continue to synthetic-action execution.
        let Some(guard) = self
            .dispatch_non_provider_step(&ctx, &mut chain_state, guard)
            .await?
        else {
            return Ok(());
        };

        self.advance_provider_or_dispatch_step(&ctx, &mut chain_state, guard)
            .await
    }

    async fn release_chain_lock(
        guard: Box<dyn acteon_state::LockGuard>,
    ) -> Result<(), GatewayError> {
        guard
            .release()
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))
    }

    async fn fail_timed_out_chain(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        chain_key: &StateKey,
        chain_state: &mut ChainState,
    ) -> Result<(), GatewayError> {
        // Stop the work, not just the chain: a parked worker task must
        // not execute after the chain has timed out.
        if let Some(WaitState::Worker { task_id, .. }) = &chain_state.wait_state {
            let task_id = task_id.clone();
            let _ = self.cancel_worker_task(namespace, tenant, &task_id).await;
        }
        chain_state.status = ChainStatus::TimedOut;
        chain_state.wait_state = None;
        chain_state.updated_at = self.clock.now();
        self.persist_chain_state(chain_key, chain_state, self.completed_chain_ttl)
            .await?;
        self.cleanup_pending_chain(namespace, tenant, chain_id)
            .await?;
        self.metrics.increment_chains_failed();
        self.emit_chain_terminal_audit(chain_state, "chain_timed_out")
            .await;
        self.emit_stream_event(StreamEvent {
            id: uuid::Uuid::now_v7().to_string(),
            timestamp: self.clock.now(),
            event_type: StreamEventType::ChainCompleted {
                chain_id: chain_id.to_string(),
                status: "timed_out".to_string(),
                execution_path: chain_state.execution_path.clone(),
            },
            namespace: namespace.to_string(),
            tenant: tenant.to_string(),
            action_type: Some(chain_state.chain_name.clone()),
            action_id: Some(chain_state.origin_action.id.to_string()),
        });
        warn!(chain_id = %chain_id, "chain timed out");
        Ok(())
    }

    async fn resolve_pinned_chain_config(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        chain_state: &ChainState,
    ) -> Result<acteon_core::ChainConfig, GatewayError> {
        if !self.provider_execution.requires_authority() {
            return self.execution_config(chain_state).await?.ok_or_else(|| {
                GatewayError::ChainError(format!(
                    "chain configuration not found: {}",
                    chain_state.chain_name
                ))
            });
        }
        let boundary = self
            .chain_execution
            .as_ref()
            .ok_or_else(|| GatewayError::ChainError("chain authority unavailable".into()))?;
        let job_id = uuid::Uuid::parse_str(chain_id)
            .map_err(|_| GatewayError::ChainError("invalid chain identity".into()))?;
        let job = boundary
            .recover_job(namespace, tenant, job_id)
            .await
            .map_err(|_| {
                GatewayError::ChainError("chain lacks admitted durable provenance".into())
            })?;
        if job.root_definition().name != chain_state.chain_name
            || acteon_executor::governed::governed_provider_input_digest(job.origin()).ok()
                != acteon_executor::governed::governed_provider_input_digest(
                    &chain_state.origin_action,
                )
                .ok()
        {
            return Err(GatewayError::ChainError(
                "chain work differs from admitted provenance".into(),
            ));
        }
        Ok(job.root_definition().clone())
    }

    #[allow(clippy::too_many_arguments)]
    async fn fail_chain_definition_changed(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        chain_key: &StateKey,
        step_idx: usize,
        chain_config: &acteon_core::ChainConfig,
        chain_state: &mut ChainState,
    ) -> Result<(), GatewayError> {
        chain_state.status = ChainStatus::Failed;
        chain_state.terminal_outcome = Some("chain_definition_changed".to_owned());
        chain_state.updated_at = self.clock.now();
        self.persist_chain_state(chain_key, chain_state, self.completed_chain_ttl)
            .await?;
        self.cleanup_pending_chain(namespace, tenant, chain_id)
            .await?;
        self.metrics.increment_chains_failed();
        self.emit_chain_terminal_audit(chain_state, "chain_definition_changed")
            .await;
        self.emit_stream_event(StreamEvent {
            id: uuid::Uuid::now_v7().to_string(),
            timestamp: self.clock.now(),
            event_type: StreamEventType::ChainCompleted {
                chain_id: chain_id.to_string(),
                status: "failed".to_string(),
                execution_path: chain_state.execution_path.clone(),
            },
            namespace: namespace.to_string(),
            tenant: tenant.to_string(),
            action_type: Some(chain_state.chain_name.clone()),
            action_id: Some(chain_state.origin_action.id.to_string()),
        });
        warn!(
            chain_id = %chain_id,
            chain_name = %chain_state.chain_name,
            step_idx,
            steps = chain_config.steps.len(),
            step_results = chain_state.step_results.len(),
            "chain definition changed incompatibly with the in-flight step index; failing the chain"
        );
        Ok(())
    }

    async fn dispatch_non_provider_step(
        &self,
        ctx: &AdvanceStepCtx<'_>,
        chain_state: &mut ChainState,
        guard: Box<dyn acteon_state::LockGuard>,
    ) -> Result<Option<Box<dyn acteon_state::LockGuard>>, GatewayError> {
        match ctx.step_config.kind() {
            StepKind::Timer(_) => {
                self.advance_chain_timer(
                    ctx.namespace,
                    ctx.tenant,
                    ctx.chain_id,
                    ctx.chain_key,
                    ctx.pending_key,
                    ctx.step_idx,
                    ctx.step_config,
                    ctx.chain_config,
                    chain_state,
                    ctx.step_index_map,
                    guard,
                )
                .await?;
                Ok(None)
            }
            StepKind::Signal(_) => {
                self.advance_chain_signal(
                    ctx.namespace,
                    ctx.tenant,
                    ctx.chain_id,
                    ctx.chain_key,
                    ctx.pending_key,
                    ctx.step_idx,
                    ctx.step_config,
                    ctx.chain_config,
                    chain_state,
                    ctx.step_index_map,
                    guard,
                )
                .await?;
                Ok(None)
            }
            StepKind::Worker(_) => {
                self.advance_chain_worker(
                    ctx.namespace,
                    ctx.tenant,
                    ctx.chain_id,
                    ctx.chain_key,
                    ctx.pending_key,
                    ctx.step_idx,
                    ctx.step_config,
                    ctx.chain_config,
                    chain_state,
                    ctx.step_index_map,
                    guard,
                )
                .await?;
                Ok(None)
            }
            StepKind::SubChain(_) => {
                self.advance_chain_sub_chain(
                    ctx.namespace,
                    ctx.tenant,
                    ctx.chain_id,
                    ctx.chain_key,
                    ctx.pending_key,
                    ctx.step_idx,
                    ctx.step_config,
                    ctx.chain_config,
                    chain_state,
                    ctx.step_index_map,
                    guard,
                )
                .await?;
                Ok(None)
            }
            StepKind::Parallel(_) => {
                self.advance_chain_parallel(
                    ctx.namespace,
                    ctx.tenant,
                    ctx.chain_id,
                    ctx.chain_key,
                    ctx.pending_key,
                    ctx.step_idx,
                    ctx.step_config,
                    ctx.chain_config,
                    chain_state,
                    ctx.step_index_map,
                    guard,
                )
                .await?;
                Ok(None)
            }
            StepKind::Provider | StepKind::Dispatch(_) => Ok(Some(guard)),
        }
    }

    fn prepare_chain_step_attempt(
        &self,
        ctx: &AdvanceStepCtx<'_>,
        chain_state: &ChainState,
        dispatch_config: Option<&acteon_core::DispatchStepConfig>,
    ) -> (Option<u32>, u32, Action, Option<ActionOutcome>) {
        let payload = crate::chain::resolve_template(
            &ctx.step_config.payload_template,
            &chain_state.origin_action,
            &chain_state.step_results,
            &ctx.chain_config.steps,
            ctx.chain_id,
            ctx.step_idx,
            &chain_state.execution_path,
            &chain_state.parallel_sub_results,
        );
        let retained_attempt = match &chain_state.wait_state {
            Some(WaitState::Provider {
                step_index,
                attempt,
                ..
            }) if *step_index == ctx.step_idx => Some(*attempt),
            _ => None,
        };
        let next_attempt = retained_attempt.unwrap_or_else(|| {
            chain_state
                .step_attempts
                .get(ctx.step_idx)
                .copied()
                .unwrap_or(0)
                + 1
        });
        let (step_action, dispatch_preflight_error) = self.build_chain_step_action(
            ctx.namespace,
            ctx.tenant,
            ctx.chain_id,
            ctx.step_idx,
            ctx.step_config,
            ctx.chain_config,
            chain_state,
            dispatch_config,
            next_attempt,
            payload,
        );
        (
            retained_attempt,
            next_attempt,
            step_action,
            dispatch_preflight_error,
        )
    }

    async fn claim_chain_step_dedup_key(
        &self,
        ctx: &AdvanceStepCtx<'_>,
        chain_state: &mut ChainState,
        next_attempt: u32,
    ) -> Result<Option<StateKey>, GatewayError> {
        let step_dedup_key = StateKey::new(
            ctx.namespace,
            ctx.tenant,
            KeyKind::Dedup,
            format!(
                "chain-step:{}:{}:a{next_attempt}",
                ctx.chain_id, ctx.step_config.name
            ),
        );
        let dedup_ttl = chain_state
            .expires_at
            .map_or(Duration::from_hours(24), |ea| {
                let remaining = ea - self.clock.now();
                Duration::from_secs(remaining.num_seconds().max(1).cast_unsigned())
            });
        let is_new = self
            .state
            .check_and_set(&step_dedup_key, "dispatched", Some(dedup_ttl))
            .await?;
        if !is_new && !self.provider_execution.requires_authority() {
            self.handle_duplicate_step_dispatch(ctx, chain_state, &step_dedup_key)
                .await?;
            return Ok(None);
        }
        Ok(Some(step_dedup_key))
    }

    async fn write_chain_step_intent_or_rearm(
        &self,
        ctx: &AdvanceStepCtx<'_>,
        chain_state: &ChainState,
        step_action: &Action,
        step_dedup_key: &StateKey,
    ) -> Result<(), GatewayError> {
        if let Err(e) = self
            .write_step_intent(step_action, ctx.chain_id, chain_state.caller.as_ref())
            .await
        {
            warn!(
                error = %e,
                chain_id = %ctx.chain_id,
                step_idx = ctx.step_idx,
                "chain step intent audit write failed — failing closed before execution"
            );
            let _ = self.state.delete(step_dedup_key).await;
            let retry_at = (self.clock.now() + chrono::Duration::seconds(5)).timestamp_millis();
            let _ = self
                .state
                .index_chain_ready(ctx.pending_key, retry_at)
                .await;
            return Err(e);
        }
        Ok(())
    }

    async fn advance_provider_or_dispatch_step(
        &self,
        ctx: &AdvanceStepCtx<'_>,
        chain_state: &mut ChainState,
        guard: Box<dyn acteon_state::LockGuard>,
    ) -> Result<(), GatewayError> {
        let dispatch_config = match ctx.step_config.kind() {
            StepKind::Dispatch(config) => Some(config),
            _ => None,
        };
        let (retained_attempt, next_attempt, mut step_action, dispatch_preflight_error) =
            self.prepare_chain_step_attempt(ctx, chain_state, dispatch_config);

        let Some(step_dedup_key) = self
            .claim_chain_step_dedup_key(ctx, chain_state, next_attempt)
            .await?
        else {
            return Self::release_chain_lock(guard).await;
        };

        if dispatch_config.is_none()
            && !self
                .enforce_chain_step_quota(
                    ctx.namespace,
                    ctx.tenant,
                    ctx.chain_id,
                    ctx.chain_key,
                    &step_dedup_key,
                    ctx.step_idx,
                    ctx.step_config,
                    chain_state,
                    &mut step_action,
                )
                .await?
        {
            return Self::release_chain_lock(guard).await;
        }

        let step_payload = step_action.payload.clone();
        if retained_attempt.is_none() && ctx.step_idx < chain_state.step_attempts.len() {
            chain_state.step_attempts[ctx.step_idx] += 1;
        }
        let step_started_at = self.clock.now();

        if dispatch_config.is_none()
            && let Err(e) = self
                .write_chain_step_intent_or_rearm(ctx, chain_state, &step_action, &step_dedup_key)
                .await
        {
            Self::release_chain_lock(guard).await?;
            return Err(e);
        }

        let step_start = self.clock.monotonic();
        let outcome = self
            .execute_chain_step_action(
                ctx,
                chain_state,
                &step_action,
                dispatch_config.is_some(),
                dispatch_preflight_error,
                next_attempt,
            )
            .await;
        let step_duration = self.clock.monotonic().saturating_sub(step_start);
        let now = self.clock.now();

        if let ActionOutcome::ProviderPending(work) = &outcome {
            self.park_chain_waiting_provider(ctx, chain_state, next_attempt, work, now)
                .await?;
            return Self::release_chain_lock(guard).await;
        }
        if retained_attempt.is_some() {
            chain_state.wait_state = None;
            chain_state.status = ChainStatus::Running;
        }

        let outcome_ctx = StepOutcomeContext {
            namespace: ctx.namespace,
            tenant: ctx.tenant,
            chain_id: ctx.chain_id,
            chain_key: ctx.chain_key,
            pending_key: ctx.pending_key,
            step_idx: ctx.step_idx,
            step_config: ctx.step_config,
            chain_config: ctx.chain_config,
            step_index_map: ctx.step_index_map,
            step_payload: &step_payload,
            step_started_at,
            step_duration,
            now,
        };
        if matches!(
            self.handle_chain_step_outcome(&outcome_ctx, chain_state, step_action, &outcome)
                .await?,
            OutcomeDisposition::RetryScheduled
        ) {
            return Ok(());
        }

        let _ = self.state.delete(&step_dedup_key).await;
        Self::release_chain_lock(guard).await?;

        // A2A bridge: best-effort projection of the authoritative chain status.
        if let Ok(Some(chain)) = self
            .get_chain_status(ctx.namespace, ctx.tenant, ctx.chain_id)
            .await
        {
            self.project_chain_to_task(&chain).await;
        }
        Ok(())
    }

    async fn handle_duplicate_step_dispatch(
        &self,
        ctx: &AdvanceStepCtx<'_>,
        chain_state: &mut ChainState,
        step_dedup_key: &StateKey,
    ) -> Result<(), GatewayError> {
        let already_advanced = if let Some(json) = self.state.get(ctx.chain_key).await? {
            serde_json::from_str::<ChainState>(&json).is_ok_and(|fresh| {
                fresh.step_results[ctx.step_idx].is_some() || fresh.current_step != ctx.step_idx
            })
        } else {
            false
        };
        if already_advanced {
            debug!(
                chain_id = %ctx.chain_id,
                step_idx = ctx.step_idx,
                "step already completed, skipping"
            );
            return Ok(());
        }

        // Crash between execute and persist: mark as interrupted failure.
        warn!(
            chain_id = %ctx.chain_id,
            step_idx = ctx.step_idx,
            "step previously dispatched but not persisted, marking as failed"
        );
        chain_state.step_results[ctx.step_idx] = Some(StepResult {
            step_name: ctx.step_config.name.clone(),
            success: false,
            response_body: None,
            error: Some("step interrupted (duplicate dispatch detected)".to_string()),
            completed_at: self.clock.now(),
            attempt: None,
            started_at: None,
        });
        chain_state.status = ChainStatus::Failed;
        chain_state.updated_at = self.clock.now();
        self.persist_chain_state(ctx.chain_key, chain_state, self.completed_chain_ttl)
            .await?;
        self.cleanup_pending_chain(ctx.namespace, ctx.tenant, ctx.chain_id)
            .await?;
        self.metrics.increment_chains_failed();
        if let Some(ref sr) = chain_state.step_results[ctx.step_idx] {
            self.emit_chain_step_audit(
                chain_state,
                ctx.step_config,
                ctx.step_idx,
                "chain_step_failed",
                sr,
                Duration::ZERO,
                None,
            )
            .await;
        }
        self.emit_chain_terminal_audit(chain_state, "chain_failed")
            .await;
        let _ = self.state.delete(step_dedup_key).await;
        Ok(())
    }

    async fn execute_chain_step_action(
        &self,
        ctx: &AdvanceStepCtx<'_>,
        chain_state: &mut ChainState,
        step_action: &Action,
        is_dispatch_step: bool,
        dispatch_preflight_error: Option<ActionOutcome>,
        next_attempt: u32,
    ) -> ActionOutcome {
        if let Some(error) = dispatch_preflight_error {
            return error;
        }
        if is_dispatch_step {
            let action_id = step_action.id.to_string();
            let caller = chain_state.caller.clone();
            return match Box::pin(self.dispatch_inner(
                step_action.clone(),
                caller.as_ref(),
                false,
                DispatchOrigin::Chain,
            ))
            .await
            {
                Ok(dispatched) => {
                    if let ActionOutcome::ChainStarted {
                        chain_id: child_chain_id,
                        ..
                    } = &dispatched
                    {
                        chain_state.child_chain_ids.push(child_chain_id.clone());
                    }
                    normalize_chain_dispatch_outcome(&action_id, dispatched)
                }
                Err(error) => {
                    warn!(
                        chain_id = %ctx.chain_id,
                        step = %ctx.step_config.name,
                        error = %error,
                        "chain dispatch step failed before producing an outcome"
                    );
                    let retryable = gateway_error_is_retryable(&error);
                    let message = match &error {
                        GatewayError::ChainError(_) => {
                            "chain dispatch rejected by ancestry or depth policy".to_owned()
                        }
                        _ => error.public_message(),
                    };
                    chain_dispatch_failure("dispatch_error", message, retryable)
                }
            };
        }
        self.execute_planned_chain_action(
            chain_state,
            std::slice::from_ref(&ctx.step_config.name),
            next_attempt,
            step_action,
        )
        .await
    }

    async fn park_chain_waiting_provider(
        &self,
        ctx: &AdvanceStepCtx<'_>,
        chain_state: &mut ChainState,
        next_attempt: u32,
        work: &acteon_core::ProviderWorkPending,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), GatewayError> {
        let next_poll_at = now + chrono::Duration::seconds(5);
        chain_state.status = ChainStatus::WaitingProvider;
        chain_state.wait_state = Some(WaitState::Provider {
            step_index: ctx.step_idx,
            attempt: next_attempt,
            pending: vec![acteon_core::chain::PendingProviderStep {
                step_path: vec![ctx.step_config.name.clone()],
                provider: ctx.step_config.provider.clone(),
                work: work.clone(),
            }],
            next_poll_at,
        });
        chain_state.updated_at = now;
        self.persist_chain_state(ctx.chain_key, chain_state, None)
            .await?;
        self.state
            .index_chain_ready(ctx.pending_key, next_poll_at.timestamp_millis())
            .await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn build_chain_step_action(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        step_idx: usize,
        step_config: &acteon_core::ChainStepConfig,
        chain_config: &acteon_core::ChainConfig,
        chain_state: &ChainState,
        dispatch_config: Option<&acteon_core::DispatchStepConfig>,
        next_attempt: u32,
        payload: serde_json::Value,
    ) -> (Action, Option<ActionOutcome>) {
        // Build the synthetic action. A provider step executes it directly;
        // a dispatch step sends it back through the full gateway pipeline.
        let (provider, action_type) = dispatch_config.map_or_else(
            || {
                (
                    step_config.provider.as_str(),
                    step_config.action_type.as_str(),
                )
            },
            |config| (config.provider.as_str(), config.action_type.as_str()),
        );
        let mut step_action = Action::new(namespace, tenant, provider, action_type, payload);
        let mut dispatch_preflight_error = None;

        if let Some(config) = dispatch_config {
            let stable_identity = format!(
                "{namespace}\0{tenant}\0{chain_id}\0{}\0{next_attempt}",
                step_config.name
            );
            step_action.id = ActionId::new(format!(
                "chain-dispatch-{}",
                uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL, stable_identity.as_bytes())
            ));
            if config.inherit_metadata {
                step_action.metadata = chain_state.origin_action.metadata.clone();
            }
            step_action
                .trace_context
                .clone_from(&chain_state.origin_action.trace_context);
            if let Some(ancestry) = chain_state
                .origin_action
                .metadata
                .labels
                .get(CHAIN_ANCESTRY_LABEL)
            {
                step_action
                    .metadata
                    .labels
                    .insert(CHAIN_ANCESTRY_LABEL.to_owned(), ancestry.clone());
            }
            if let Some(root_action_id) = chain_state
                .origin_action
                .metadata
                .labels
                .get(CHAIN_ROOT_ACTION_LABEL)
            {
                step_action
                    .metadata
                    .labels
                    .insert(CHAIN_ROOT_ACTION_LABEL.to_owned(), root_action_id.clone());
            }
            step_action
                .metadata
                .labels
                .insert(CHAIN_PARENT_ID_LABEL.to_owned(), chain_id.to_owned());
            step_action
                .metadata
                .labels
                .insert(CHAIN_PARENT_STEP_LABEL.to_owned(), step_idx.to_string());
            step_action
                .metadata
                .labels
                .entry(CHAIN_ROOT_ACTION_LABEL.to_owned())
                .or_insert_with(|| chain_state.origin_action.id.to_string());

            step_action.dedup_key = if let Some(template) = &config.dedup_key {
                let resolved = crate::chain::resolve_template(
                    &serde_json::Value::String(template.clone()),
                    &chain_state.origin_action,
                    &chain_state.step_results,
                    &chain_config.steps,
                    chain_id,
                    step_idx,
                    &chain_state.execution_path,
                    &chain_state.parallel_sub_results,
                );
                match resolved {
                    serde_json::Value::String(value) if !value.trim().is_empty() => Some(value),
                    _ => {
                        dispatch_preflight_error = Some(chain_dispatch_failure(
                            "invalid_dedup_key",
                            "dispatch dedup_key template must resolve to a non-empty string"
                                .to_owned(),
                            false,
                        ));
                        None
                    }
                }
            } else {
                Some(format!(
                    "chain-dispatch:{chain_id}:{}:a{next_attempt}",
                    step_config.name
                ))
            };
        }
        self.sign_server_action(&mut step_action);
        (step_action, dispatch_preflight_error)
    }

    #[allow(clippy::too_many_arguments)]
    async fn enforce_chain_step_quota(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        chain_key: &StateKey,
        step_dedup_key: &StateKey,
        step_idx: usize,
        step_config: &acteon_core::ChainStepConfig,
        chain_state: &mut ChainState,
        step_action: &mut Action,
    ) -> Result<bool, GatewayError> {
        const MAX_QUOTA_DEGRADE_HOPS: usize = 3;
        let mut hops = 0usize;
        let mut blocked: Option<ActionOutcome> = None;
        loop {
            // Chain steps run asynchronously from the original
            // dispatch — the user-facing caller is not in scope,
            // so principal-scoped policies never match a chain
            // step. Tenant-wide and provider-scoped budgets are
            // still enforced normally.
            let quota_outcome = if hops == 0 {
                self.check_quota(step_action, None).await?
            } else {
                // Fallback mode: only provider-scoped policies
                // are re-evaluated so the generic tenant-wide
                // budget is not double-charged on each degrade
                // hop.
                self.check_quota_fallback(step_action, None).await?
            };
            let Some(quota_outcome) = quota_outcome else {
                break;
            };
            match quota_outcome {
                ActionOutcome::QuotaExceeded {
                    ref overage_behavior,
                    ..
                } if overage_behavior.starts_with("degrade:") && hops < MAX_QUOTA_DEGRADE_HOPS => {
                    if let Some(fallback) = overage_behavior.strip_prefix("degrade:") {
                        info!(
                            chain_id = %chain_id,
                            step = %step_config.name,
                            from = %step_action.provider,
                            to = %fallback,
                            "quota exceeded — degrading chain step to fallback provider"
                        );
                        step_action.provider = fallback.into();
                        hops += 1;
                        continue;
                    }
                    blocked = Some(quota_outcome);
                    break;
                }
                ActionOutcome::QuotaExceeded {
                    ref overage_behavior,
                    ..
                } if overage_behavior == "block" || overage_behavior.starts_with("degrade:") => {
                    // Block, or a degrade that exhausted the hop limit.
                    blocked = Some(quota_outcome);
                    break;
                }
                _ => {
                    // Warn / Notify already recorded by check_quota;
                    // proceed with execution on the current provider.
                    break;
                }
            }
        }
        if blocked.is_some() {
            self.fail_chain_on_quota_exceeded(
                namespace,
                tenant,
                chain_id,
                chain_key,
                step_dedup_key,
                step_idx,
                step_config,
                chain_state,
            )
            .await?;
            return Ok(false);
        }
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    async fn fail_chain_on_quota_exceeded(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        chain_key: &StateKey,
        step_dedup_key: &StateKey,
        step_idx: usize,
        step_config: &acteon_core::ChainStepConfig,
        chain_state: &mut ChainState,
    ) -> Result<(), GatewayError> {
        let now = self.clock.now();
        chain_state.step_results[step_idx] = Some(StepResult {
            step_name: step_config.name.clone(),
            success: false,
            response_body: None,
            error: Some("quota exceeded — chain step blocked".to_string()),
            completed_at: now,
            attempt: None,
            started_at: None,
        });
        chain_state.status = ChainStatus::Failed;
        chain_state.updated_at = now;
        self.persist_chain_state(chain_key, chain_state, self.completed_chain_ttl)
            .await?;
        self.cleanup_pending_chain(namespace, tenant, chain_id)
            .await?;
        self.metrics.increment_chains_failed();
        if let Some(ref sr) = chain_state.step_results[step_idx] {
            self.emit_chain_step_audit(
                chain_state,
                step_config,
                step_idx,
                "chain_step_quota_exceeded",
                sr,
                Duration::ZERO,
                None,
            )
            .await;
        }
        self.emit_chain_terminal_audit(chain_state, "chain_failed")
            .await;
        let _ = self.state.delete(step_dedup_key).await;
        Ok(())
    }
}
