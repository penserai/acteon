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

impl Gateway {
    /// Advance a chain execution by running the next pending step.
    ///
    /// This method is called by the background processor to resume chain
    /// execution after the initial dispatch or a crash.
    #[allow(clippy::too_many_lines)]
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
            guard
                .release()
                .await
                .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
            return Ok(());
        }

        // Check timeout.
        if let Some(expires_at) = chain_state.expires_at
            && self.clock.now() >= expires_at
            && chain_state.status != ChainStatus::WaitingProvider
        {
            // Stop the work, not just the chain: a parked worker task must
            // not execute after the chain has timed out.
            if let Some(WaitState::Worker { task_id, .. }) = &chain_state.wait_state {
                let task_id = task_id.clone();
                let _ = self.cancel_worker_task(namespace, tenant, &task_id).await;
            }
            chain_state.status = ChainStatus::TimedOut;
            chain_state.wait_state = None;
            chain_state.updated_at = self.clock.now();
            self.persist_chain_state(&chain_key, &mut chain_state, self.completed_chain_ttl)
                .await?;
            self.cleanup_pending_chain(namespace, tenant, chain_id)
                .await?;
            self.metrics.increment_chains_failed();
            self.emit_chain_terminal_audit(&chain_state, "chain_timed_out")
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
            guard
                .release()
                .await
                .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
            warn!(chain_id = %chain_id, "chain timed out");
            return Ok(());
        }

        // Resolve the definition pinned at execution start (pinned store /
        // legacy embedded snapshot / pre-pinning registry fallback) so that
        // editing a chain never changes in-flight executions.
        let chain_config = if self.provider_execution.requires_authority() {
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
            job.root_definition().clone()
        } else {
            self.execution_config(&chain_state).await?.ok_or_else(|| {
                GatewayError::ChainError(format!(
                    "chain configuration not found: {}",
                    chain_state.chain_name
                ))
            })?
        };

        // Compute the step index map from the effective (pinned) config —
        // the registry cache may reflect a newer definition version.
        let step_index_map = chain_config.step_index_map();

        let step_idx = chain_state.current_step;

        // Defensive bounds check. A chain definition can be replaced
        // mid-flight (`PUT /v1/chains`) with FEWER steps than an in-flight
        // chain has already advanced past — the no-back-compat policy allows
        // shrinking a definition. The persisted `current_step` would then index
        // the freshly-loaded (shrunk) `chain_config.steps` out of bounds and
        // panic the background advancer. Fail the chain closed instead, in the
        // same shape as the timeout terminal path above.
        // A definition edited mid-flight can leave `step_idx` (the persisted
        // `current_step`) inconsistent with the freshly-loaded config (shrunk →
        // out of bounds on `chain_config.steps`) OR with the chain's own
        // per-step vectors (grown → out of bounds on `step_results` /
        // `step_attempts` / `step_history`, which are sized to the chain's
        // ORIGINAL length). Either way, fail the chain closed instead of
        // panicking the background advancer.
        if step_idx >= chain_config.steps.len() || step_idx >= chain_state.step_results.len() {
            chain_state.status = ChainStatus::Failed;
            chain_state.terminal_outcome = Some("chain_definition_changed".to_owned());
            chain_state.updated_at = self.clock.now();
            self.persist_chain_state(&chain_key, &mut chain_state, self.completed_chain_ttl)
                .await?;
            self.cleanup_pending_chain(namespace, tenant, chain_id)
                .await?;
            self.metrics.increment_chains_failed();
            self.emit_chain_terminal_audit(&chain_state, "chain_definition_changed")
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
            guard
                .release()
                .await
                .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
            warn!(
                chain_id = %chain_id,
                chain_name = %chain_state.chain_name,
                step_idx,
                steps = chain_config.steps.len(),
                step_results = chain_state.step_results.len(),
                "chain definition changed incompatibly with the in-flight step index; failing the chain"
            );
            return Ok(());
        }

        let step_config = &chain_config.steps[step_idx];

        // Exhaustive step-kind dispatch. The wait-style kinds park or resume
        // the chain and return; only `Provider` falls through to the
        // synthetic-action dispatch below the match.
        match step_config.kind() {
            // --- Durable timer step handling ---
            StepKind::Timer(_) => {
                return self
                    .advance_chain_timer(
                        namespace,
                        tenant,
                        chain_id,
                        &chain_key,
                        &pending_key,
                        step_idx,
                        step_config,
                        &chain_config,
                        &mut chain_state,
                        &step_index_map,
                        guard,
                    )
                    .await;
            }

            // --- Wait-for-signal step handling ---
            StepKind::Signal(_) => {
                return self
                    .advance_chain_signal(
                        namespace,
                        tenant,
                        chain_id,
                        &chain_key,
                        &pending_key,
                        step_idx,
                        step_config,
                        &chain_config,
                        &mut chain_state,
                        &step_index_map,
                        guard,
                    )
                    .await;
            }

            // --- Worker-queue step handling ---
            StepKind::Worker(_) => {
                return self
                    .advance_chain_worker(
                        namespace,
                        tenant,
                        chain_id,
                        &chain_key,
                        &pending_key,
                        step_idx,
                        step_config,
                        &chain_config,
                        &mut chain_state,
                        &step_index_map,
                        guard,
                    )
                    .await;
            }

            // --- Sub-chain step handling ---
            StepKind::SubChain(_) => {
                return self
                    .advance_chain_sub_chain(
                        namespace,
                        tenant,
                        chain_id,
                        &chain_key,
                        &pending_key,
                        step_idx,
                        step_config,
                        &chain_config,
                        &mut chain_state,
                        &step_index_map,
                        guard,
                    )
                    .await;
            }

            // --- Parallel step handling ---
            StepKind::Parallel(_) => {
                return self
                    .advance_chain_parallel(
                        namespace,
                        tenant,
                        chain_id,
                        &chain_key,
                        &pending_key,
                        step_idx,
                        step_config,
                        &chain_config,
                        &mut chain_state,
                        &step_index_map,
                        guard,
                    )
                    .await;
            }

            // Provider and full-pipeline dispatch steps fall through to the
            // action construction below.
            StepKind::Provider | StepKind::Dispatch(_) => {}
        }

        let dispatch_config = match step_config.kind() {
            StepKind::Dispatch(config) => Some(config),
            _ => None,
        };

        // Resolve the payload template.
        let payload = crate::chain::resolve_template(
            &step_config.payload_template,
            &chain_state.origin_action,
            &chain_state.step_results,
            &chain_config.steps,
            chain_id,
            step_idx,
            &chain_state.execution_path,
            &chain_state.parallel_sub_results,
        );

        // Use step name + attempt number in the claim key to handle both
        // branching chains and retries.
        let retained_attempt = match &chain_state.wait_state {
            Some(WaitState::Provider {
                step_index,
                attempt,
                ..
            }) if *step_index == step_idx => Some(*attempt),
            _ => None,
        };
        let next_attempt = retained_attempt.unwrap_or_else(|| {
            chain_state
                .step_attempts
                .get(step_idx)
                .copied()
                .unwrap_or(0)
                + 1
        });

        let (mut step_action, dispatch_preflight_error) = self.build_chain_step_action(
            namespace,
            tenant,
            chain_id,
            step_idx,
            step_config,
            &chain_config,
            &chain_state,
            dispatch_config,
            next_attempt,
            payload,
        );

        // Idempotency: ensure this step is not executed twice.
        let step_dedup_key = StateKey::new(
            namespace,
            tenant,
            KeyKind::Dedup,
            format!("chain-step:{chain_id}:{}:a{next_attempt}", step_config.name),
        );
        let dedup_ttl = chain_state.expires_at.map_or(
            Duration::from_hours(24), // 24h default
            |ea| {
                let remaining = ea - self.clock.now();
                Duration::from_secs(remaining.num_seconds().max(1).cast_unsigned())
            },
        );
        let is_new = self
            .state
            .check_and_set(&step_dedup_key, "dispatched", Some(dedup_ttl))
            .await?;

        if !is_new && !self.provider_execution.requires_authority() {
            // Step was previously dispatched. Reload chain state to check progress.
            let already_advanced = if let Some(json) = self.state.get(&chain_key).await? {
                serde_json::from_str::<ChainState>(&json).is_ok_and(|fresh| {
                    // For branching chains, check if the step result is already
                    // recorded. For linear chains, the index check is sufficient.
                    fresh.step_results[step_idx].is_some() || fresh.current_step != step_idx
                })
            } else {
                false
            };

            if already_advanced {
                // Result was persisted; skip gracefully.
                debug!(
                    chain_id = %chain_id,
                    step_idx = step_idx,
                    "step already completed, skipping"
                );
                guard
                    .release()
                    .await
                    .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
                return Ok(());
            }

            // Crash between execute and persist: mark as interrupted failure.
            warn!(
                chain_id = %chain_id,
                step_idx = step_idx,
                "step previously dispatched but not persisted, marking as failed"
            );
            chain_state.step_results[step_idx] = Some(StepResult {
                step_name: step_config.name.clone(),
                success: false,
                response_body: None,
                error: Some("step interrupted (duplicate dispatch detected)".to_string()),
                completed_at: self.clock.now(),
                attempt: None,
                started_at: None,
            });
            chain_state.status = ChainStatus::Failed;
            chain_state.updated_at = self.clock.now();
            self.persist_chain_state(&chain_key, &mut chain_state, self.completed_chain_ttl)
                .await?;
            self.cleanup_pending_chain(namespace, tenant, chain_id)
                .await?;
            self.metrics.increment_chains_failed();
            if let Some(ref sr) = chain_state.step_results[step_idx] {
                self.emit_chain_step_audit(
                    &chain_state,
                    step_config,
                    step_idx,
                    "chain_step_failed",
                    sr,
                    Duration::ZERO,
                    None,
                )
                .await;
            }
            self.emit_chain_terminal_audit(&chain_state, "chain_failed")
                .await;
            let _ = self.state.delete(&step_dedup_key).await;
            guard
                .release()
                .await
                .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
            return Ok(());
        }

        // Enforce tenant quota for direct provider steps so chains cannot
        // bypass limits. Full-pipeline dispatch steps perform this inside
        // `dispatch_inner`.
        if dispatch_config.is_none()
            && !self
                .enforce_chain_step_quota(
                    namespace,
                    tenant,
                    chain_id,
                    &chain_key,
                    &step_dedup_key,
                    step_idx,
                    step_config,
                    &mut chain_state,
                    &mut step_action,
                )
                .await?
        {
            guard
                .release()
                .await
                .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
            return Ok(());
        }

        let step_payload = step_action.payload.clone();

        // Increment attempt counter before execution (retry-aware).
        if retained_attempt.is_none() && step_idx < chain_state.step_attempts.len() {
            chain_state.step_attempts[step_idx] += 1;
        }

        let step_started_at = self.clock.now();

        // Compliance fail-closed (pre-execution intent record), mirroring the
        // single-dispatch step 3f. If the intent cannot be durably recorded we
        // abort before any side effect: drop the per-step dedup claim so the
        // retry re-claims, re-arm the chain in the ready index (it was removed
        // at the top of advance_chain, and the worker only re-drives via that
        // index — so without this the chain would be orphaned), release the
        // lock, and return. Nothing has executed, so a transient audit outage
        // is simply retried on a later tick.
        if dispatch_config.is_none()
            && let Err(e) = self
                .write_step_intent(&step_action, chain_id, chain_state.caller.as_ref())
                .await
        {
            warn!(
                error = %e,
                chain_id = %chain_id,
                step_idx,
                "chain step intent audit write failed — failing closed before execution"
            );
            let _ = self.state.delete(&step_dedup_key).await;
            let retry_at = (self.clock.now() + chrono::Duration::seconds(5)).timestamp_millis();
            let _ = self.state.index_chain_ready(&pending_key, retry_at).await;
            guard
                .release()
                .await
                .map_err(|le| GatewayError::LockFailed(le.to_string()))?;
            return Err(e);
        }

        let step_start = self.clock.monotonic();
        let outcome = if let Some(error) = dispatch_preflight_error {
            error
        } else if dispatch_config.is_some() {
            let action_id = step_action.id.to_string();
            let caller = chain_state.caller.clone();
            match Box::pin(self.dispatch_inner(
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
                        chain_id = %chain_id,
                        step = %step_config.name,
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
            }
        } else {
            self.execute_planned_chain_action(
                &chain_state,
                std::slice::from_ref(&step_config.name),
                next_attempt,
                &step_action,
            )
            .await
        };
        let step_duration = self.clock.monotonic().saturating_sub(step_start);
        let now = self.clock.now();

        if let ActionOutcome::ProviderPending(work) = &outcome {
            let next_poll_at = now + chrono::Duration::seconds(5);
            chain_state.status = ChainStatus::WaitingProvider;
            chain_state.wait_state = Some(WaitState::Provider {
                step_index: step_idx,
                attempt: next_attempt,
                pending: vec![acteon_core::chain::PendingProviderStep {
                    step_path: vec![step_config.name.clone()],
                    provider: step_config.provider.clone(),
                    work: work.clone(),
                }],
                next_poll_at,
            });
            chain_state.updated_at = now;
            self.persist_chain_state(&chain_key, &mut chain_state, None)
                .await?;
            self.state
                .index_chain_ready(&pending_key, next_poll_at.timestamp_millis())
                .await?;
            guard
                .release()
                .await
                .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
            return Ok(());
        }
        if retained_attempt.is_some() {
            chain_state.wait_state = None;
            chain_state.status = ChainStatus::Running;
        }

        let outcome_ctx = StepOutcomeContext {
            namespace,
            tenant,
            chain_id,
            chain_key: &chain_key,
            pending_key: &pending_key,
            step_idx,
            step_config,
            chain_config: &chain_config,
            step_index_map: &step_index_map,
            step_payload: &step_payload,
            step_started_at,
            step_duration,
            now,
        };
        if matches!(
            self.handle_chain_step_outcome(&outcome_ctx, &mut chain_state, step_action, &outcome)
                .await?,
            OutcomeDisposition::RetryScheduled
        ) {
            return Ok(());
        }

        // Clean up the dedup key after the step result has been persisted.
        let _ = self.state.delete(&step_dedup_key).await;

        guard
            .release()
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;

        // A2A bridge: if this chain backs an A2A Task, project the
        // chain's current status onto the task. The chain row is
        // authoritative — load the final state and project best-
        // effort (a projection hiccup must not unwind the chain
        // mutation that just succeeded).
        if let Ok(Some(chain)) = self.get_chain_status(namespace, tenant, chain_id).await {
            self.project_chain_to_task(&chain).await;
        }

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
