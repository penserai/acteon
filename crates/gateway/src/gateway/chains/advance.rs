use std::time::Duration;

use tracing::{debug, info, instrument, warn};

use acteon_core::chain::WaitState;
use acteon_core::{
    Action, ActionId, ActionOutcome, ChainState, ChainStatus, ExecutionEventType, StepKind,
    StepResult, StreamEvent, StreamEventType,
};
use acteon_state::{KeyKind, StateKey};

use crate::error::GatewayError;
use crate::gateway::DispatchOrigin;

use super::{
    CHAIN_ANCESTRY_LABEL, CHAIN_PARENT_ID_LABEL, CHAIN_PARENT_STEP_LABEL, CHAIN_ROOT_ACTION_LABEL,
    Gateway, chain_dispatch_failure, chain_step_action_type, gateway_error_is_retryable,
    normalize_chain_dispatch_outcome,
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
            StepKind::Timer(timer_cfg) => {
                let now = self.clock.now();
                let wait = chain_state.wait_state.clone();
                match wait {
                    Some(WaitState::Timer {
                        step_index,
                        fire_at,
                    }) if step_index == step_idx => {
                        if now >= fire_at {
                            chain_state.wait_state = None;
                            chain_state.status = ChainStatus::Running;
                            self.append_execution_history(
                                namespace,
                                tenant,
                                chain_id,
                                ExecutionEventType::TimerFired {
                                    step_name: step_config.name.clone(),
                                },
                                None,
                            )
                            .await;
                            let step_result = StepResult::new(
                                step_config.name.clone(),
                                true,
                                Some(serde_json::json!({ "fired_at": now.to_rfc3339() })),
                                None,
                                now,
                            );
                            self.complete_wait_step(
                                namespace,
                                tenant,
                                chain_id,
                                &chain_key,
                                &pending_key,
                                &chain_config,
                                &mut chain_state,
                                step_idx,
                                step_config,
                                step_result,
                                &step_index_map,
                                "chain_step_completed",
                            )
                            .await?;
                        } else {
                            // Spurious wake — re-arm at the fire time (or the
                            // chain deadline, whichever is first).
                            if let Some(wake) =
                                Self::park_wake_at_ms(Some(fire_at), chain_state.expires_at)
                            {
                                self.state.index_chain_ready(&pending_key, wake).await?;
                            }
                        }
                    }
                    _ => {
                        #[allow(clippy::cast_possible_wrap)]
                        let fire_at = timer_cfg.until.unwrap_or_else(|| {
                            now + chrono::Duration::seconds(
                                timer_cfg.duration_seconds.unwrap_or(0) as i64
                            )
                        });
                        chain_state.wait_state = Some(WaitState::Timer {
                            step_index: step_idx,
                            fire_at,
                        });
                        chain_state.status = ChainStatus::WaitingTimer;
                        chain_state.updated_at = now;
                        self.persist_chain_state(&chain_key, &mut chain_state, None)
                            .await?;
                        self.append_execution_history(
                            namespace,
                            tenant,
                            chain_id,
                            ExecutionEventType::TimerStarted {
                                step_name: step_config.name.clone(),
                                fire_at,
                            },
                            None,
                        )
                        .await;
                        if let Some(wake) =
                            Self::park_wake_at_ms(Some(fire_at), chain_state.expires_at)
                        {
                            self.state.index_chain_ready(&pending_key, wake).await?;
                        }
                        debug!(
                            chain_id = %chain_id,
                            step = %step_config.name,
                            %fire_at,
                            "durable timer started"
                        );
                    }
                }
                guard
                    .release()
                    .await
                    .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
                return Ok(());
            }

            // --- Wait-for-signal step handling ---
            StepKind::Signal(signal_cfg) => {
                let now = self.clock.now();

                // Consume a buffered signal if one has already been delivered
                // (whether the chain was waiting or the signal arrived early).
                if let Some(payload) = self
                    .peek_buffered_signal(namespace, tenant, chain_id, &signal_cfg.signal_name)
                    .await?
                {
                    chain_state.wait_state = None;
                    chain_state.status = ChainStatus::Running;
                    let step_result =
                        StepResult::new(step_config.name.clone(), true, Some(payload), None, now);
                    self.complete_wait_step(
                        namespace,
                        tenant,
                        chain_id,
                        &chain_key,
                        &pending_key,
                        &chain_config,
                        &mut chain_state,
                        step_idx,
                        step_config,
                        step_result,
                        &step_index_map,
                        "chain_step_completed",
                    )
                    .await?;
                    // Pop only after the consuming chain state is persisted; a
                    // crash in between re-delivers the signal (at-least-once)
                    // instead of losing it.
                    self.pop_buffered_signal(namespace, tenant, chain_id, &signal_cfg.signal_name)
                        .await;
                    guard
                        .release()
                        .await
                        .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
                    return Ok(());
                }

                let wait = chain_state.wait_state.clone();
                match wait {
                    Some(WaitState::Signal {
                        step_index,
                        signal_name,
                        timeout_at,
                        on_timeout,
                    }) if step_index == step_idx => {
                        if timeout_at.is_some_and(|t| now >= t) {
                            chain_state.wait_state = None;
                            self.append_execution_history(
                                namespace,
                                tenant,
                                chain_id,
                                ExecutionEventType::SignalTimedOut {
                                    step_name: step_config.name.clone(),
                                    signal_name: signal_name.clone(),
                                },
                                None,
                            )
                            .await;
                            let step_result = StepResult::new(
                                step_config.name.clone(),
                                false,
                                None,
                                Some(format!("signal wait timed out: {signal_name}")),
                                now,
                            );
                            let timeout_target = on_timeout
                                .as_deref()
                                .and_then(|t| step_index_map.get(t).copied());
                            if let Some(target) = timeout_target {
                                // Jump to the configured timeout step.
                                chain_state.step_results[step_idx] = Some(step_result.clone());
                                chain_state.status = ChainStatus::Running;
                                chain_state.current_step = target;
                                chain_state.updated_at = now;
                                chain_state
                                    .execution_path
                                    .push(chain_config.steps[target].name.clone());
                                self.persist_chain_state(&chain_key, &mut chain_state, None)
                                    .await?;
                                let ready_at =
                                    chain_config.steps[target].delay_seconds.map_or(0, |d| {
                                        now.timestamp_millis() + (d.cast_signed() * 1000)
                                    });
                                self.state.index_chain_ready(&pending_key, ready_at).await?;
                                self.emit_chain_step_audit(
                                    &chain_state,
                                    step_config,
                                    step_idx,
                                    "chain_step_timed_out",
                                    &step_result,
                                    Duration::ZERO,
                                    None,
                                )
                                .await;
                            } else {
                                chain_state.status = ChainStatus::Running;
                                self.fail_wait_step(
                                    namespace,
                                    tenant,
                                    chain_id,
                                    &chain_key,
                                    &pending_key,
                                    &chain_config,
                                    &mut chain_state,
                                    step_idx,
                                    step_config,
                                    step_result,
                                    &step_index_map,
                                )
                                .await?;
                            }
                        } else if let Some(wake) =
                            Self::park_wake_at_ms(timeout_at, chain_state.expires_at)
                        {
                            // Spurious wake — re-arm at the timeout / deadline.
                            self.state.index_chain_ready(&pending_key, wake).await?;
                        }
                    }
                    _ => {
                        #[allow(clippy::cast_possible_wrap)]
                        let timeout_at = signal_cfg
                            .timeout_seconds
                            .map(|s| now + chrono::Duration::seconds(s as i64));
                        chain_state.wait_state = Some(WaitState::Signal {
                            step_index: step_idx,
                            signal_name: signal_cfg.signal_name.clone(),
                            timeout_at,
                            on_timeout: signal_cfg.on_timeout.clone(),
                        });
                        chain_state.status = ChainStatus::WaitingSignal;
                        chain_state.updated_at = now;
                        self.persist_chain_state(&chain_key, &mut chain_state, None)
                            .await?;
                        self.append_execution_history(
                            namespace,
                            tenant,
                            chain_id,
                            ExecutionEventType::SignalAwaited {
                                step_name: step_config.name.clone(),
                                signal_name: signal_cfg.signal_name.clone(),
                                timeout_at,
                            },
                            None,
                        )
                        .await;
                        if let Some(wake) =
                            Self::park_wake_at_ms(timeout_at, chain_state.expires_at)
                        {
                            self.state.index_chain_ready(&pending_key, wake).await?;
                        }
                        debug!(
                            chain_id = %chain_id,
                            step = %step_config.name,
                            signal = %signal_cfg.signal_name,
                            "chain waiting for signal"
                        );
                    }
                }
                guard
                    .release()
                    .await
                    .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
                return Ok(());
            }

            // --- Worker-queue step handling ---
            StepKind::Worker(worker_cfg) => {
                let now = self.clock.now();
                let action_type = worker_cfg
                    .action_type
                    .clone()
                    .unwrap_or_else(|| step_config.name.clone());
                let wait = chain_state.wait_state.clone();
                match wait {
                    Some(WaitState::Worker {
                        step_index,
                        task_id,
                        timeout_at,
                        ..
                    }) if step_index == step_idx => {
                        // If the task already settled but the resume hook was
                        // lost (crash between settle and resume), self-heal here.
                        let task = self.get_worker_task(namespace, tenant, &task_id).await?;
                        match task {
                            Some(task)
                                if task.status == acteon_core::WorkerTaskStatus::Completed =>
                            {
                                // Mirror the resume hook's history event so the
                                // timeline is identical whichever path resumed.
                                self.append_execution_history(
                                    namespace,
                                    tenant,
                                    chain_id,
                                    ExecutionEventType::TaskCompleted {
                                        step_name: step_config.name.clone(),
                                        task_id: task.task_id.clone(),
                                        attempt: task.attempt,
                                    },
                                    None,
                                )
                                .await;
                                chain_state.wait_state = None;
                                chain_state.status = ChainStatus::Running;
                                let step_result = StepResult::new(
                                    step_config.name.clone(),
                                    true,
                                    Some(task.result.clone().unwrap_or_default()),
                                    None,
                                    now,
                                );
                                self.complete_wait_step(
                                    namespace,
                                    tenant,
                                    chain_id,
                                    &chain_key,
                                    &pending_key,
                                    &chain_config,
                                    &mut chain_state,
                                    step_idx,
                                    step_config,
                                    step_result,
                                    &step_index_map,
                                    "chain_step_completed",
                                )
                                .await?;
                            }
                            Some(task)
                                if task.status == acteon_core::WorkerTaskStatus::Failed
                                    || task.status == acteon_core::WorkerTaskStatus::Cancelled =>
                            {
                                self.append_execution_history(
                                    namespace,
                                    tenant,
                                    chain_id,
                                    ExecutionEventType::TaskFailed {
                                        step_name: step_config.name.clone(),
                                        task_id: task.task_id.clone(),
                                        attempt: task.attempt,
                                        error: task.error.clone().unwrap_or_default(),
                                    },
                                    None,
                                )
                                .await;
                                chain_state.wait_state = None;
                                chain_state.status = ChainStatus::Running;
                                let step_result = StepResult::new(
                                    step_config.name.clone(),
                                    false,
                                    None,
                                    Some(task.error.clone().unwrap_or_else(|| {
                                        format!("worker task {:?}", task.status)
                                    })),
                                    now,
                                );
                                self.fail_wait_step(
                                    namespace,
                                    tenant,
                                    chain_id,
                                    &chain_key,
                                    &pending_key,
                                    &chain_config,
                                    &mut chain_state,
                                    step_idx,
                                    step_config,
                                    step_result,
                                    &step_index_map,
                                )
                                .await?;
                            }
                            _ if timeout_at.is_some_and(|t| now >= t) => {
                                // Worker-step timeout: cancel the task and fail
                                // the step per its failure policy.
                                let _ = self.cancel_worker_task(namespace, tenant, &task_id).await;
                                chain_state.wait_state = None;
                                chain_state.status = ChainStatus::Running;
                                self.append_execution_history(
                                    namespace,
                                    tenant,
                                    chain_id,
                                    ExecutionEventType::TaskFailed {
                                        step_name: step_config.name.clone(),
                                        task_id: task_id.clone(),
                                        attempt: 0,
                                        error: "worker step timed out".into(),
                                    },
                                    None,
                                )
                                .await;
                                let step_result = StepResult::new(
                                    step_config.name.clone(),
                                    false,
                                    None,
                                    Some("worker step timed out".into()),
                                    now,
                                );
                                self.fail_wait_step(
                                    namespace,
                                    tenant,
                                    chain_id,
                                    &chain_key,
                                    &pending_key,
                                    &chain_config,
                                    &mut chain_state,
                                    step_idx,
                                    step_config,
                                    step_result,
                                    &step_index_map,
                                )
                                .await?;
                            }
                            _ => {
                                // Still pending/leased — re-arm the timeout /
                                // chain deadline, if any; completion wakes the
                                // chain.
                                if let Some(wake) =
                                    Self::park_wake_at_ms(timeout_at, chain_state.expires_at)
                                {
                                    self.state.index_chain_ready(&pending_key, wake).await?;
                                }
                            }
                        }
                    }
                    _ => {
                        // A task is persisted before the parent can record its
                        // wait. If that parent write was interrupted, adopt the
                        // authoritative task instead of enqueuing a second
                        // external delivery for the same chain step.
                        if let Some(task) = self
                            .find_worker_task_for_chain_step(
                                &crate::task_queue::ChainWorkerTaskIdentity {
                                    namespace,
                                    tenant,
                                    chain_id,
                                    step_index: step_idx,
                                    step_name: &step_config.name,
                                    queue: &worker_cfg.queue,
                                    action_type: &action_type,
                                    admitted_after: chain_state.updated_at,
                                },
                            )
                            .await?
                        {
                            let task_id = task.task_id.clone();
                            #[allow(clippy::cast_possible_wrap)]
                            let timeout_at = worker_cfg.timeout_seconds.map(|seconds| {
                                task.created_at + chrono::Duration::seconds(seconds as i64)
                            });
                            chain_state.wait_state = Some(WaitState::Worker {
                                step_index: step_idx,
                                task_id: task.task_id.clone(),
                                queue: worker_cfg.queue.clone(),
                                timeout_at,
                            });
                            chain_state.status = ChainStatus::WaitingWorker;
                            chain_state.updated_at = now;
                            self.persist_chain_state(&chain_key, &mut chain_state, None)
                                .await?;
                            self.append_execution_history(
                                namespace,
                                tenant,
                                chain_id,
                                ExecutionEventType::TaskEnqueued {
                                    step_name: step_config.name.clone(),
                                    task_id: task_id.clone(),
                                    queue: worker_cfg.queue.clone(),
                                },
                                None,
                            )
                            .await;
                            let wake = (!task.status.is_active())
                                .then_some(now.timestamp_millis())
                                .or_else(|| {
                                    Self::park_wake_at_ms(timeout_at, chain_state.expires_at)
                                });
                            if let Some(wake) = wake {
                                self.state.index_chain_ready(&pending_key, wake).await?;
                            }
                            debug!(
                                chain_id = %chain_id,
                                %task_id,
                                step = %step_config.name,
                                "adopted interrupted worker-task admission"
                            );
                            guard
                                .release()
                                .await
                                .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
                            return Ok(());
                        }

                        // First arrival: enqueue the task and pause the chain.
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
                        let task = acteon_core::WorkerTask::new_at(
                            namespace,
                            tenant,
                            &worker_cfg.queue,
                            action_type,
                            payload,
                            self.clock.now(),
                        )
                        .with_max_attempts(
                            worker_cfg
                                .max_attempts
                                .unwrap_or(acteon_core::DEFAULT_TASK_MAX_ATTEMPTS),
                        )
                        .for_chain_step(
                            chain_id,
                            step_idx,
                            &step_config.name,
                        );
                        let task_id = task.task_id.clone();
                        self.enqueue_worker_task(task).await?;

                        #[allow(clippy::cast_possible_wrap)]
                        let timeout_at = worker_cfg
                            .timeout_seconds
                            .map(|s| now + chrono::Duration::seconds(s as i64));
                        chain_state.wait_state = Some(WaitState::Worker {
                            step_index: step_idx,
                            task_id: task_id.clone(),
                            queue: worker_cfg.queue.clone(),
                            timeout_at,
                        });
                        chain_state.status = ChainStatus::WaitingWorker;
                        chain_state.updated_at = now;
                        self.persist_chain_state(&chain_key, &mut chain_state, None)
                            .await?;
                        self.append_execution_history(
                            namespace,
                            tenant,
                            chain_id,
                            ExecutionEventType::TaskEnqueued {
                                step_name: step_config.name.clone(),
                                task_id,
                                queue: worker_cfg.queue.clone(),
                            },
                            None,
                        )
                        .await;
                        if let Some(wake) =
                            Self::park_wake_at_ms(timeout_at, chain_state.expires_at)
                        {
                            self.state.index_chain_ready(&pending_key, wake).await?;
                        }
                        debug!(
                            chain_id = %chain_id,
                            step = %step_config.name,
                            queue = %worker_cfg.queue,
                            "worker task enqueued; chain waiting"
                        );
                    }
                }
                guard
                    .release()
                    .await
                    .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
                return Ok(());
            }

            // --- Sub-chain step handling ---
            StepKind::SubChain(sub_chain_name) => {
                // Look for an existing child chain for this step.
                let existing_child = self
                    .find_child_chain_for_step(&chain_state, sub_chain_name, step_idx)
                    .await?;

                match existing_child {
                    None => {
                        // No child chain yet — start one.
                        let child_id = self
                            .start_sub_chain(&mut chain_state, step_idx, sub_chain_name)
                            .await?;

                        chain_state.status = ChainStatus::WaitingSubChain;
                        chain_state.updated_at = self.clock.now();
                        self.persist_chain_state(&chain_key, &mut chain_state, None)
                            .await?;

                        // Re-index to poll again in 5 seconds.
                        let ready_at = self.clock.now().timestamp_millis() + 5000;
                        self.state.index_chain_ready(&pending_key, ready_at).await?;

                        debug!(
                            chain_id = %chain_id,
                            child_chain_id = %child_id,
                            sub_chain = %sub_chain_name,
                            "sub-chain started, parent waiting"
                        );

                        guard
                            .release()
                            .await
                            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
                        return Ok(());
                    }
                    Some(child_state) => {
                        // The child primary row records the parent relation.
                        // A crash after that row but before the parent CAS
                        // leaves this redundant link absent; preserve the
                        // discovered child when the parent is next persisted.
                        if !chain_state.child_chain_ids.contains(&child_state.chain_id) {
                            chain_state
                                .child_chain_ids
                                .push(child_state.chain_id.clone());
                        }
                        match child_state.status {
                            ChainStatus::Completed => {
                                // Sub-chain completed — extract result and continue.
                                let step_result =
                                    self.extract_sub_chain_result(sub_chain_name, &child_state);
                                chain_state.step_results[step_idx] = Some(step_result.clone());
                                chain_state.status = ChainStatus::Running;
                                chain_state.updated_at = self.clock.now();

                                let next_step_idx = Self::resolve_next_step(
                                    &chain_config,
                                    step_idx,
                                    &step_result,
                                    &step_index_map,
                                );

                                if let Some(next_idx) = next_step_idx {
                                    chain_state.current_step = next_idx;
                                    chain_state
                                        .execution_path
                                        .push(chain_config.steps[next_idx].name.clone());
                                    self.persist_chain_state(&chain_key, &mut chain_state, None)
                                        .await?;
                                    let ready_at =
                                        chain_config.steps[next_idx].delay_seconds.map_or(0, |d| {
                                            self.clock.now().timestamp_millis()
                                                + (d.cast_signed() * 1000)
                                        });
                                    self.state.index_chain_ready(&pending_key, ready_at).await?;
                                } else {
                                    chain_state.status = ChainStatus::Completed;
                                    self.persist_chain_state(
                                        &chain_key,
                                        &mut chain_state,
                                        self.completed_chain_ttl,
                                    )
                                    .await?;
                                    self.cleanup_pending_chain(namespace, tenant, chain_id)
                                        .await?;
                                    self.metrics.increment_chains_completed();
                                    self.emit_chain_terminal_audit(&chain_state, "chain_completed")
                                        .await;
                                    info!(chain_id = %chain_id, "chain completed successfully");
                                }

                                guard
                                    .release()
                                    .await
                                    .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
                                return Ok(());
                            }
                            ChainStatus::Failed
                            | ChainStatus::TimedOut
                            | ChainStatus::Cancelled => {
                                // Sub-chain failed — apply step on_failure policy.
                                let error_msg = format!(
                                    "sub-chain `{sub_chain_name}` {:?}",
                                    child_state.status
                                );
                                let step_result = StepResult {
                                    step_name: format!("sub_chain:{sub_chain_name}"),
                                    success: false,
                                    response_body: None,
                                    error: Some(error_msg.clone()),
                                    completed_at: self.clock.now(),
                                    attempt: None,
                                    started_at: None,
                                };
                                chain_state.step_results[step_idx] = Some(step_result.clone());
                                chain_state.status = ChainStatus::Running;

                                let step_policy = step_config
                                    .on_failure
                                    .as_ref()
                                    .unwrap_or(&acteon_core::chain::StepFailurePolicy::Abort);

                                match step_policy {
                                    acteon_core::chain::StepFailurePolicy::Abort => {
                                        chain_state.status = ChainStatus::Failed;
                                        chain_state.updated_at = self.clock.now();
                                        self.persist_chain_state(
                                            &chain_key,
                                            &mut chain_state,
                                            self.completed_chain_ttl,
                                        )
                                        .await?;
                                        self.cleanup_pending_chain(namespace, tenant, chain_id)
                                            .await?;
                                        self.metrics.increment_chains_failed();
                                        self.emit_chain_terminal_audit(
                                            &chain_state,
                                            "chain_failed",
                                        )
                                        .await;
                                        warn!(
                                            chain_id = %chain_id,
                                            sub_chain = %sub_chain_name,
                                            "sub-chain failed, aborting parent chain"
                                        );
                                    }
                                    acteon_core::chain::StepFailurePolicy::Skip => {
                                        let next_step_idx = Self::resolve_next_step(
                                            &chain_config,
                                            step_idx,
                                            &step_result,
                                            &step_index_map,
                                        );
                                        if let Some(next_idx) = next_step_idx {
                                            chain_state.current_step = next_idx;
                                            chain_state.updated_at = self.clock.now();
                                            chain_state
                                                .execution_path
                                                .push(chain_config.steps[next_idx].name.clone());
                                            self.persist_chain_state(
                                                &chain_key,
                                                &mut chain_state,
                                                None,
                                            )
                                            .await?;
                                            let ready_at = chain_config.steps[next_idx]
                                                .delay_seconds
                                                .map_or(0, |d| {
                                                    self.clock.now().timestamp_millis()
                                                        + (d.cast_signed() * 1000)
                                                });
                                            self.state
                                                .index_chain_ready(&pending_key, ready_at)
                                                .await?;
                                        } else {
                                            chain_state.status = ChainStatus::Completed;
                                            chain_state.updated_at = self.clock.now();
                                            self.persist_chain_state(
                                                &chain_key,
                                                &mut chain_state,
                                                self.completed_chain_ttl,
                                            )
                                            .await?;
                                            self.cleanup_pending_chain(namespace, tenant, chain_id)
                                                .await?;
                                            self.metrics.increment_chains_completed();
                                            self.emit_chain_terminal_audit(
                                                &chain_state,
                                                "chain_completed",
                                            )
                                            .await;
                                        }
                                    }
                                    acteon_core::chain::StepFailurePolicy::Dlq => {
                                        chain_state.status = ChainStatus::Failed;
                                        chain_state.updated_at = self.clock.now();
                                        self.persist_chain_state(
                                            &chain_key,
                                            &mut chain_state,
                                            self.completed_chain_ttl,
                                        )
                                        .await?;
                                        self.cleanup_pending_chain(namespace, tenant, chain_id)
                                            .await?;
                                        self.metrics.increment_chains_failed();
                                        self.emit_chain_terminal_audit(
                                            &chain_state,
                                            "chain_failed",
                                        )
                                        .await;
                                    }
                                }

                                guard
                                    .release()
                                    .await
                                    .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
                                return Ok(());
                            }
                            ChainStatus::Running
                            | ChainStatus::WaitingSubChain
                            | ChainStatus::WaitingParallel
                            | ChainStatus::WaitingTimer
                            | ChainStatus::WaitingSignal
                            | ChainStatus::WaitingWorker
                            | ChainStatus::WaitingProvider => {
                                // Still running — re-schedule poll in 5 seconds.
                                chain_state.status = ChainStatus::WaitingSubChain;
                                chain_state.updated_at = self.clock.now();
                                self.persist_chain_state(&chain_key, &mut chain_state, None)
                                    .await?;
                                let ready_at = self.clock.now().timestamp_millis() + 5000;
                                self.state.index_chain_ready(&pending_key, ready_at).await?;

                                guard
                                    .release()
                                    .await
                                    .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
                                return Ok(());
                            }
                        }
                    }
                }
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

        // Idempotency: ensure this step is not executed twice.
        let step_dedup_key = StateKey::new(
            namespace,
            tenant,
            KeyKind::Dedup,
            format!("chain-step:{chain_id}:{}:a{next_attempt}", step_config.name),
        );
        let dedup_ttl = chain_state.expires_at.map_or(
            Duration::from_secs(86400), // 24h default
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
        // `dispatch_inner`. Degrade outcomes swap the provider and
        // re-check so the fallback provider's own budget is also
        // enforced (matching the semantics in `dispatch_inner`).
        // The hop limit prevents a misconfigured chain of degrade
        // policies from looping indefinitely.
        if dispatch_config.is_none() {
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
                    self.check_quota(&step_action, None).await?
                } else {
                    // Fallback mode: only provider-scoped policies
                    // are re-evaluated so the generic tenant-wide
                    // budget is not double-charged on each degrade
                    // hop.
                    self.check_quota_fallback(&step_action, None).await?
                };
                let Some(quota_outcome) = quota_outcome else {
                    break;
                };
                match quota_outcome {
                    ActionOutcome::QuotaExceeded {
                        ref overage_behavior,
                        ..
                    } if overage_behavior.starts_with("degrade:")
                        && hops < MAX_QUOTA_DEGRADE_HOPS =>
                    {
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
                    } if overage_behavior == "block"
                        || overage_behavior.starts_with("degrade:") =>
                    {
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
            if let Some(_blocked) = blocked {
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
                        "chain_step_quota_exceeded",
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

        let current_attempt = if step_idx < chain_state.step_attempts.len() {
            chain_state.step_attempts[step_idx]
        } else {
            1
        };

        match &outcome {
            ActionOutcome::Executed(resp) => {
                // Record successful attempt in history.
                if step_idx < chain_state.step_history.len() {
                    chain_state.step_history[step_idx].push(acteon_core::chain::StepAttempt {
                        attempt: current_attempt,
                        started_at: step_started_at,
                        completed_at: now,
                        success: true,
                        response_body: Some(resp.body.clone()),
                        error: None,
                        duration_ms: step_duration.as_millis().try_into().unwrap_or(u64::MAX),
                    });
                }

                let step_result = StepResult {
                    step_name: step_config.name.clone(),
                    success: true,
                    response_body: Some(resp.body.clone()),
                    error: None,
                    completed_at: now,
                    attempt: Some(current_attempt),
                    started_at: Some(step_started_at),
                };
                chain_state.step_results[step_idx] = Some(step_result.clone());

                // Determine next step using branch evaluation.
                let next_step_idx =
                    Self::resolve_next_step(&chain_config, step_idx, &step_result, &step_index_map);

                if let Some(next_idx) = next_step_idx {
                    // Advance to the next step (may be non-sequential for branching).
                    chain_state.current_step = next_idx;
                    chain_state.updated_at = now;
                    chain_state
                        .execution_path
                        .push(chain_config.steps[next_idx].name.clone());
                    self.persist_chain_state(&chain_key, &mut chain_state, None)
                        .await?;
                    let ready_at = chain_config.steps[next_idx]
                        .delay_seconds
                        .map_or(0, |d| now.timestamp_millis() + (d.cast_signed() * 1000));
                    self.state.index_chain_ready(&pending_key, ready_at).await?;
                    // step success, more steps
                    self.emit_chain_step_audit(
                        &chain_state,
                        step_config,
                        step_idx,
                        "chain_step_completed",
                        &step_result,
                        step_duration,
                        Some(&step_payload),
                    )
                    .await;
                    self.emit_stream_event(StreamEvent {
                        id: uuid::Uuid::now_v7().to_string(),
                        timestamp: self.clock.now(),
                        event_type: StreamEventType::ChainStepCompleted {
                            chain_id: chain_id.to_string(),
                            step_name: step_config.name.clone(),
                            step_index: step_idx,
                            success: true,
                            next_step: Some(chain_config.steps[next_idx].name.clone()),
                        },
                        namespace: namespace.to_string(),
                        tenant: tenant.to_string(),
                        action_type: Some(chain_step_action_type(step_config)),
                        action_id: Some(chain_state.origin_action.id.to_string()),
                    });
                } else {
                    // Chain completed successfully.
                    chain_state.status = ChainStatus::Completed;
                    chain_state.updated_at = now;
                    self.persist_chain_state(
                        &chain_key,
                        &mut chain_state,
                        self.completed_chain_ttl,
                    )
                    .await?;
                    self.cleanup_pending_chain(namespace, tenant, chain_id)
                        .await?;
                    self.metrics.increment_chains_completed();
                    // step success, chain completed
                    self.emit_chain_step_audit(
                        &chain_state,
                        step_config,
                        step_idx,
                        "chain_step_completed",
                        &step_result,
                        step_duration,
                        Some(&step_payload),
                    )
                    .await;
                    self.emit_chain_terminal_audit(&chain_state, "chain_completed")
                        .await;
                    self.emit_stream_event(StreamEvent {
                        id: uuid::Uuid::now_v7().to_string(),
                        timestamp: self.clock.now(),
                        event_type: StreamEventType::ChainStepCompleted {
                            chain_id: chain_id.to_string(),
                            step_name: step_config.name.clone(),
                            step_index: step_idx,
                            success: true,
                            next_step: None,
                        },
                        namespace: namespace.to_string(),
                        tenant: tenant.to_string(),
                        action_type: Some(chain_step_action_type(step_config)),
                        action_id: Some(chain_state.origin_action.id.to_string()),
                    });
                    self.emit_stream_event(StreamEvent {
                        id: uuid::Uuid::now_v7().to_string(),
                        timestamp: self.clock.now(),
                        event_type: StreamEventType::ChainCompleted {
                            chain_id: chain_id.to_string(),
                            status: "completed".to_string(),
                            execution_path: chain_state.execution_path.clone(),
                        },
                        namespace: namespace.to_string(),
                        tenant: tenant.to_string(),
                        action_type: Some(chain_state.chain_name.clone()),
                        action_id: Some(chain_state.origin_action.id.to_string()),
                    });
                    info!(chain_id = %chain_id, "chain completed successfully");
                }
            }
            ActionOutcome::Failed(err) => {
                let current_attempt = if step_idx < chain_state.step_attempts.len() {
                    chain_state.step_attempts[step_idx]
                } else {
                    1
                };

                // Record this attempt in step history.
                if step_idx < chain_state.step_history.len() {
                    chain_state.step_history[step_idx].push(acteon_core::chain::StepAttempt {
                        attempt: current_attempt,
                        started_at: step_started_at,
                        completed_at: now,
                        success: false,
                        response_body: None,
                        error: Some(err.message.clone()),
                        duration_ms: step_duration.as_millis().try_into().unwrap_or(u64::MAX),
                    });
                }

                // Check retry policy before applying on_failure.
                if let Some(ref retry_policy) = step_config.retry
                    && current_attempt <= retry_policy.max_retries
                    && err.retryable
                {
                    let delay_ms = retry_policy.compute_delay_ms(current_attempt);
                    info!(
                        chain_id = %chain_id,
                        step = %step_config.name,
                        attempt = current_attempt,
                        max_retries = retry_policy.max_retries,
                        delay_ms = delay_ms,
                        "step failed, scheduling retry"
                    );

                    // Clear dedup key so the retry can execute.
                    let dedup_key = StateKey::new(
                        namespace,
                        tenant,
                        KeyKind::Dedup,
                        format!(
                            "chain-step:{chain_id}:{}:a{current_attempt}",
                            step_config.name
                        ),
                    );
                    let _ = self.state.delete(&dedup_key).await;

                    // Don't record a final step_result yet — leave it as None for re-execution.
                    chain_state.step_results[step_idx] = None;
                    chain_state.updated_at = now;
                    self.persist_chain_state(&chain_key, &mut chain_state, None)
                        .await?;

                    let ready_at =
                        now.timestamp_millis() + i64::try_from(delay_ms).unwrap_or(i64::MAX);
                    self.state.index_chain_ready(&pending_key, ready_at).await?;

                    // Emit retry audit event.
                    let retry_result = StepResult {
                        step_name: step_config.name.clone(),
                        success: false,
                        response_body: None,
                        error: Some(err.message.clone()),
                        completed_at: now,
                        attempt: Some(current_attempt),
                        started_at: Some(step_started_at),
                    };
                    self.emit_chain_step_audit(
                        &chain_state,
                        step_config,
                        step_idx,
                        "chain_step_retrying",
                        &retry_result,
                        step_duration,
                        Some(&step_payload),
                    )
                    .await;

                    return Ok(());
                }

                let step_policy = step_config
                    .on_failure
                    .as_ref()
                    .unwrap_or(&acteon_core::chain::StepFailurePolicy::Abort);

                chain_state.step_results[step_idx] = Some(StepResult {
                    step_name: step_config.name.clone(),
                    success: false,
                    response_body: None,
                    error: Some(err.message.clone()),
                    completed_at: now,
                    attempt: Some(current_attempt),
                    started_at: Some(step_started_at),
                });

                match step_policy {
                    acteon_core::chain::StepFailurePolicy::Abort => {
                        chain_state.status = ChainStatus::Failed;
                        chain_state.updated_at = now;
                        self.persist_chain_state(
                            &chain_key,
                            &mut chain_state,
                            self.completed_chain_ttl,
                        )
                        .await?;
                        self.cleanup_pending_chain(namespace, tenant, chain_id)
                            .await?;
                        self.metrics.increment_chains_failed();
                        // #5: step failed, Abort
                        if let Some(ref sr) = chain_state.step_results[step_idx] {
                            self.emit_chain_step_audit(
                                &chain_state,
                                step_config,
                                step_idx,
                                "chain_step_failed",
                                sr,
                                step_duration,
                                Some(&step_payload),
                            )
                            .await;
                        }
                        self.emit_chain_terminal_audit(&chain_state, "chain_failed")
                            .await;
                        self.emit_stream_event(StreamEvent {
                            id: uuid::Uuid::now_v7().to_string(),
                            timestamp: self.clock.now(),
                            event_type: StreamEventType::ChainStepCompleted {
                                chain_id: chain_id.to_string(),
                                step_name: step_config.name.clone(),
                                step_index: step_idx,
                                success: false,
                                next_step: None,
                            },
                            namespace: namespace.to_string(),
                            tenant: tenant.to_string(),
                            action_type: Some(chain_step_action_type(step_config)),
                            action_id: Some(chain_state.origin_action.id.to_string()),
                        });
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
                            step = %step_config.name,
                            "chain step failed, aborting"
                        );
                    }
                    acteon_core::chain::StepFailurePolicy::Skip => {
                        // For skip, also evaluate branch conditions (a failed
                        // step may branch to a recovery step).
                        let skip_result = chain_state.step_results[step_idx]
                            .as_ref()
                            .expect("step result was just set")
                            .clone();
                        let next_step_idx = Self::resolve_next_step(
                            &chain_config,
                            step_idx,
                            &skip_result,
                            &step_index_map,
                        );

                        if let Some(next_idx) = next_step_idx {
                            chain_state.current_step = next_idx;
                            chain_state.updated_at = now;
                            chain_state
                                .execution_path
                                .push(chain_config.steps[next_idx].name.clone());
                            self.persist_chain_state(&chain_key, &mut chain_state, None)
                                .await?;
                            let ready_at = chain_config.steps[next_idx]
                                .delay_seconds
                                .map_or(0, |d| now.timestamp_millis() + (d.cast_signed() * 1000));
                            self.state.index_chain_ready(&pending_key, ready_at).await?;
                            // step failed, Skip, more steps
                            self.emit_chain_step_audit(
                                &chain_state,
                                step_config,
                                step_idx,
                                "chain_step_skipped",
                                &skip_result,
                                step_duration,
                                Some(&step_payload),
                            )
                            .await;
                            self.emit_stream_event(StreamEvent {
                                id: uuid::Uuid::now_v7().to_string(),
                                timestamp: self.clock.now(),
                                event_type: StreamEventType::ChainStepCompleted {
                                    chain_id: chain_id.to_string(),
                                    step_name: step_config.name.clone(),
                                    step_index: step_idx,
                                    success: false,
                                    next_step: Some(chain_config.steps[next_idx].name.clone()),
                                },
                                namespace: namespace.to_string(),
                                tenant: tenant.to_string(),
                                action_type: Some(chain_step_action_type(step_config)),
                                action_id: Some(chain_state.origin_action.id.to_string()),
                            });
                        } else {
                            chain_state.status = ChainStatus::Completed;
                            chain_state.updated_at = now;
                            self.persist_chain_state(
                                &chain_key,
                                &mut chain_state,
                                self.completed_chain_ttl,
                            )
                            .await?;
                            self.cleanup_pending_chain(namespace, tenant, chain_id)
                                .await?;
                            self.metrics.increment_chains_completed();
                            // step failed, Skip, chain completed
                            self.emit_chain_step_audit(
                                &chain_state,
                                step_config,
                                step_idx,
                                "chain_step_skipped",
                                &skip_result,
                                step_duration,
                                Some(&step_payload),
                            )
                            .await;
                            self.emit_chain_terminal_audit(&chain_state, "chain_completed")
                                .await;
                            self.emit_stream_event(StreamEvent {
                                id: uuid::Uuid::now_v7().to_string(),
                                timestamp: self.clock.now(),
                                event_type: StreamEventType::ChainStepCompleted {
                                    chain_id: chain_id.to_string(),
                                    step_name: step_config.name.clone(),
                                    step_index: step_idx,
                                    success: false,
                                    next_step: None,
                                },
                                namespace: namespace.to_string(),
                                tenant: tenant.to_string(),
                                action_type: Some(chain_step_action_type(step_config)),
                                action_id: Some(chain_state.origin_action.id.to_string()),
                            });
                            self.emit_stream_event(StreamEvent {
                                id: uuid::Uuid::now_v7().to_string(),
                                timestamp: self.clock.now(),
                                event_type: StreamEventType::ChainCompleted {
                                    chain_id: chain_id.to_string(),
                                    status: "completed".to_string(),
                                    execution_path: chain_state.execution_path.clone(),
                                },
                                namespace: namespace.to_string(),
                                tenant: tenant.to_string(),
                                action_type: Some(chain_state.chain_name.clone()),
                                action_id: Some(chain_state.origin_action.id.to_string()),
                            });
                        }
                    }
                    acteon_core::chain::StepFailurePolicy::Dlq => {
                        if let Some(ref dlq) = self.dlq
                            && dlq
                                .push(step_action, err.message.clone(), err.attempts)
                                .await
                                .is_err()
                        {
                            tracing::error!(
                                "failed action was not retained in dead-letter storage"
                            );
                        }
                        chain_state.status = ChainStatus::Failed;
                        chain_state.updated_at = now;
                        self.persist_chain_state(
                            &chain_key,
                            &mut chain_state,
                            self.completed_chain_ttl,
                        )
                        .await?;
                        self.cleanup_pending_chain(namespace, tenant, chain_id)
                            .await?;
                        self.metrics.increment_chains_failed();
                        // #8: step failed, Dlq
                        if let Some(ref sr) = chain_state.step_results[step_idx] {
                            self.emit_chain_step_audit(
                                &chain_state,
                                step_config,
                                step_idx,
                                "chain_step_failed",
                                sr,
                                step_duration,
                                Some(&step_payload),
                            )
                            .await;
                        }
                        self.emit_chain_terminal_audit(&chain_state, "chain_failed")
                            .await;
                        if let Some(ref sr) = chain_state.step_results[step_idx] {
                            self.emit_stream_event(StreamEvent {
                                id: uuid::Uuid::now_v7().to_string(),
                                timestamp: self.clock.now(),
                                event_type: StreamEventType::ChainStepCompleted {
                                    chain_id: chain_id.to_string(),
                                    step_name: sr.step_name.clone(),
                                    step_index: step_idx,
                                    success: false,
                                    next_step: None,
                                },
                                namespace: namespace.to_string(),
                                tenant: tenant.to_string(),
                                action_type: Some(chain_step_action_type(step_config)),
                                action_id: Some(chain_state.origin_action.id.to_string()),
                            });
                        }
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
                    }
                }
            }
            _ => {
                // Unexpected outcome — treat as failure.
                chain_state.step_results[step_idx] = Some(StepResult {
                    step_name: step_config.name.clone(),
                    success: false,
                    response_body: None,
                    error: Some(format!("unexpected outcome: {outcome:?}")),
                    completed_at: now,
                    attempt: None,
                    started_at: None,
                });
                chain_state.status = ChainStatus::Failed;
                chain_state.updated_at = now;
                self.persist_chain_state(&chain_key, &mut chain_state, self.completed_chain_ttl)
                    .await?;
                self.cleanup_pending_chain(namespace, tenant, chain_id)
                    .await?;
                self.metrics.increment_chains_failed();
                // #9: unexpected outcome
                if let Some(ref sr) = chain_state.step_results[step_idx] {
                    self.emit_chain_step_audit(
                        &chain_state,
                        step_config,
                        step_idx,
                        "chain_step_failed",
                        sr,
                        step_duration,
                        Some(&step_payload),
                    )
                    .await;
                }
                self.emit_chain_terminal_audit(&chain_state, "chain_failed")
                    .await;
                self.emit_stream_event(StreamEvent {
                    id: uuid::Uuid::now_v7().to_string(),
                    timestamp: self.clock.now(),
                    event_type: StreamEventType::ChainStepCompleted {
                        chain_id: chain_id.to_string(),
                        step_name: step_config.name.clone(),
                        step_index: step_idx,
                        success: false,
                        next_step: None,
                    },
                    namespace: namespace.to_string(),
                    tenant: tenant.to_string(),
                    action_type: Some(chain_step_action_type(step_config)),
                    action_id: Some(chain_state.origin_action.id.to_string()),
                });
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
            }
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
}
