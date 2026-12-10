use std::collections::HashMap;
use std::time::Duration;

use tracing::{debug, info, warn};

use acteon_core::chain::WaitState;
use acteon_core::{
    ChainConfig, ChainState, ChainStatus, ChainStepConfig, ExecutionEventType, StepKind, StepResult,
};
use acteon_state::StateKey;

use crate::error::GatewayError;

use super::Gateway;

impl Gateway {
    /// Handle a durable timer step: park until `fire_at` or resume once elapsed.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn advance_chain_timer(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        chain_key: &StateKey,
        pending_key: &StateKey,
        step_idx: usize,
        step_config: &ChainStepConfig,
        chain_config: &ChainConfig,
        chain_state: &mut ChainState,
        step_index_map: &HashMap<String, usize>,
        guard: Box<dyn acteon_state::LockGuard>,
    ) -> Result<(), GatewayError> {
        let StepKind::Timer(timer_cfg) = step_config.kind() else {
            unreachable!("advance_chain_timer called on a non-timer step")
        };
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
                        chain_key,
                        pending_key,
                        chain_config,
                        chain_state,
                        step_idx,
                        step_config,
                        step_result,
                        step_index_map,
                        "chain_step_completed",
                    )
                    .await?;
                } else {
                    // Spurious wake — re-arm at the fire time (or the
                    // chain deadline, whichever is first).
                    if let Some(wake) = Self::park_wake_at_ms(Some(fire_at), chain_state.expires_at)
                    {
                        self.state.index_chain_ready(pending_key, wake).await?;
                    }
                }
            }
            _ => {
                #[allow(clippy::cast_possible_wrap)]
                let fire_at = timer_cfg.until.unwrap_or_else(|| {
                    now + chrono::Duration::seconds(timer_cfg.duration_seconds.unwrap_or(0) as i64)
                });
                chain_state.wait_state = Some(WaitState::Timer {
                    step_index: step_idx,
                    fire_at,
                });
                chain_state.status = ChainStatus::WaitingTimer;
                chain_state.updated_at = now;
                self.persist_chain_state(chain_key, chain_state, None)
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
                if let Some(wake) = Self::park_wake_at_ms(Some(fire_at), chain_state.expires_at) {
                    self.state.index_chain_ready(pending_key, wake).await?;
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
        Ok(())
    }

    /// Handle a wait-for-signal step: resume on signal, handle timeout, or park.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub(super) async fn advance_chain_signal(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        chain_key: &StateKey,
        pending_key: &StateKey,
        step_idx: usize,
        step_config: &ChainStepConfig,
        chain_config: &ChainConfig,
        chain_state: &mut ChainState,
        step_index_map: &HashMap<String, usize>,
        guard: Box<dyn acteon_state::LockGuard>,
    ) -> Result<(), GatewayError> {
        let StepKind::Signal(signal_cfg) = step_config.kind() else {
            unreachable!("advance_chain_signal called on a non-signal step")
        };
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
                chain_key,
                pending_key,
                chain_config,
                chain_state,
                step_idx,
                step_config,
                step_result,
                step_index_map,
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
                        self.persist_chain_state(chain_key, chain_state, None)
                            .await?;
                        let ready_at = chain_config.steps[target]
                            .delay_seconds
                            .map_or(0, |d| now.timestamp_millis() + (d.cast_signed() * 1000));
                        self.state.index_chain_ready(pending_key, ready_at).await?;
                        self.emit_chain_step_audit(
                            chain_state,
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
                            chain_key,
                            pending_key,
                            chain_config,
                            chain_state,
                            step_idx,
                            step_config,
                            step_result,
                            step_index_map,
                        )
                        .await?;
                    }
                } else if let Some(wake) = Self::park_wake_at_ms(timeout_at, chain_state.expires_at)
                {
                    // Spurious wake — re-arm at the timeout / deadline.
                    self.state.index_chain_ready(pending_key, wake).await?;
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
                self.persist_chain_state(chain_key, chain_state, None)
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
                if let Some(wake) = Self::park_wake_at_ms(timeout_at, chain_state.expires_at) {
                    self.state.index_chain_ready(pending_key, wake).await?;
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
        Ok(())
    }

    /// Handle a worker-queue step: dispatch to a queue, resume on completion, or handle timeout.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn advance_chain_worker(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        chain_key: &StateKey,
        pending_key: &StateKey,
        step_idx: usize,
        step_config: &ChainStepConfig,
        chain_config: &ChainConfig,
        chain_state: &mut ChainState,
        step_index_map: &HashMap<String, usize>,
        guard: Box<dyn acteon_state::LockGuard>,
    ) -> Result<(), GatewayError> {
        let StepKind::Worker(worker_cfg) = step_config.kind() else {
            unreachable!("advance_chain_worker called on a non-worker step")
        };
        let now = self.clock.now();
        let action_type = worker_cfg
            .action_type
            .clone()
            .unwrap_or_else(|| step_config.name.clone());
        match chain_state.wait_state.clone() {
            Some(WaitState::Worker {
                step_index,
                task_id,
                timeout_at,
                ..
            }) if step_index == step_idx => {
                self.resume_waiting_worker_step(
                    namespace,
                    tenant,
                    chain_id,
                    chain_key,
                    pending_key,
                    step_idx,
                    step_config,
                    chain_config,
                    chain_state,
                    step_index_map,
                    &task_id,
                    timeout_at,
                    now,
                )
                .await?;
            }
            _ => {
                if !self
                    .adopt_interrupted_worker_task(
                        namespace,
                        tenant,
                        chain_id,
                        chain_key,
                        pending_key,
                        step_idx,
                        step_config,
                        worker_cfg,
                        &action_type,
                        chain_state,
                        now,
                    )
                    .await?
                {
                    self.enqueue_new_worker_step(
                        namespace,
                        tenant,
                        chain_id,
                        chain_key,
                        pending_key,
                        step_idx,
                        step_config,
                        chain_config,
                        worker_cfg,
                        action_type,
                        chain_state,
                        now,
                    )
                    .await?;
                }
            }
        }
        guard
            .release()
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
        Ok(())
    }

    /// Reconcile a chain already parked in `WaitState::Worker`: self-heal
    /// settled tasks, enforce step timeout, or re-arm the wake deadline.
    #[allow(clippy::too_many_arguments)]
    async fn resume_waiting_worker_step(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        chain_key: &StateKey,
        pending_key: &StateKey,
        step_idx: usize,
        step_config: &ChainStepConfig,
        chain_config: &ChainConfig,
        chain_state: &mut ChainState,
        step_index_map: &HashMap<String, usize>,
        task_id: &str,
        timeout_at: Option<chrono::DateTime<chrono::Utc>>,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), GatewayError> {
        let task = self.get_worker_task(namespace, tenant, task_id).await?;
        match task {
            Some(task) if task.status == acteon_core::WorkerTaskStatus::Completed => {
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
                    chain_key,
                    pending_key,
                    chain_config,
                    chain_state,
                    step_idx,
                    step_config,
                    step_result,
                    step_index_map,
                    "chain_step_completed",
                )
                .await?;
            }
            Some(task)
                if task.status == acteon_core::WorkerTaskStatus::Failed
                    || task.status == acteon_core::WorkerTaskStatus::Cancelled =>
            {
                let history_err = task.error.clone().unwrap_or_default();
                let step_err = task
                    .error
                    .clone()
                    .unwrap_or_else(|| format!("worker task {:?}", task.status));
                self.fail_waiting_worker_step(
                    namespace,
                    tenant,
                    chain_id,
                    chain_key,
                    pending_key,
                    chain_config,
                    chain_state,
                    step_idx,
                    step_config,
                    step_index_map,
                    task.task_id,
                    task.attempt,
                    history_err,
                    step_err,
                    now,
                )
                .await?;
            }
            _ if timeout_at.is_some_and(|t| now >= t) => {
                let _ = self.cancel_worker_task(namespace, tenant, task_id).await;
                self.fail_waiting_worker_step(
                    namespace,
                    tenant,
                    chain_id,
                    chain_key,
                    pending_key,
                    chain_config,
                    chain_state,
                    step_idx,
                    step_config,
                    step_index_map,
                    task_id.to_owned(),
                    0,
                    "worker step timed out".into(),
                    "worker step timed out".into(),
                    now,
                )
                .await?;
            }
            _ => {
                if let Some(wake) = Self::park_wake_at_ms(timeout_at, chain_state.expires_at) {
                    self.state.index_chain_ready(pending_key, wake).await?;
                }
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn fail_waiting_worker_step(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        chain_key: &StateKey,
        pending_key: &StateKey,
        chain_config: &ChainConfig,
        chain_state: &mut ChainState,
        step_idx: usize,
        step_config: &ChainStepConfig,
        step_index_map: &HashMap<String, usize>,
        task_id: String,
        attempt: u32,
        history_error: String,
        step_error: String,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), GatewayError> {
        chain_state.wait_state = None;
        chain_state.status = ChainStatus::Running;
        self.append_execution_history(
            namespace,
            tenant,
            chain_id,
            ExecutionEventType::TaskFailed {
                step_name: step_config.name.clone(),
                task_id,
                attempt,
                error: history_error,
            },
            None,
        )
        .await;
        let step_result =
            StepResult::new(step_config.name.clone(), false, None, Some(step_error), now);
        self.fail_wait_step(
            namespace,
            tenant,
            chain_id,
            chain_key,
            pending_key,
            chain_config,
            chain_state,
            step_idx,
            step_config,
            step_result,
            step_index_map,
        )
        .await
    }

    /// Adopt an already-persisted worker task if a prior admission crashed
    /// before the parent chain state could record `WaitState::Worker`.
    #[allow(clippy::too_many_arguments)]
    async fn adopt_interrupted_worker_task(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        chain_key: &StateKey,
        pending_key: &StateKey,
        step_idx: usize,
        step_config: &ChainStepConfig,
        worker_cfg: &acteon_core::WorkerStepConfig,
        action_type: &str,
        chain_state: &mut ChainState,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<bool, GatewayError> {
        let Some(task) = self
            .find_worker_task_for_chain_step(&crate::task_queue::ChainWorkerTaskIdentity {
                namespace,
                tenant,
                chain_id,
                step_index: step_idx,
                step_name: &step_config.name,
                queue: &worker_cfg.queue,
                action_type,
                admitted_after: chain_state.updated_at,
            })
            .await?
        else {
            return Ok(false);
        };
        let task_id = task.task_id.clone();
        #[allow(clippy::cast_possible_wrap)]
        let timeout_at = worker_cfg
            .timeout_seconds
            .map(|seconds| task.created_at + chrono::Duration::seconds(seconds as i64));
        chain_state.wait_state = Some(WaitState::Worker {
            step_index: step_idx,
            task_id: task.task_id.clone(),
            queue: worker_cfg.queue.clone(),
            timeout_at,
        });
        chain_state.status = ChainStatus::WaitingWorker;
        chain_state.updated_at = now;
        self.persist_chain_state(chain_key, chain_state, None)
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
            .or_else(|| Self::park_wake_at_ms(timeout_at, chain_state.expires_at));
        if let Some(wake) = wake {
            self.state.index_chain_ready(pending_key, wake).await?;
        }
        debug!(
            chain_id = %chain_id,
            %task_id,
            step = %step_config.name,
            "adopted interrupted worker-task admission"
        );
        Ok(true)
    }

    /// Enqueue a new worker task for the step and park the chain in `WaitingWorker`.
    #[allow(clippy::too_many_arguments)]
    async fn enqueue_new_worker_step(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        chain_key: &StateKey,
        pending_key: &StateKey,
        step_idx: usize,
        step_config: &ChainStepConfig,
        chain_config: &ChainConfig,
        worker_cfg: &acteon_core::WorkerStepConfig,
        action_type: String,
        chain_state: &mut ChainState,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), GatewayError> {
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
        .for_chain_step(chain_id, step_idx, &step_config.name);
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
        self.persist_chain_state(chain_key, chain_state, None)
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
        if let Some(wake) = Self::park_wake_at_ms(timeout_at, chain_state.expires_at) {
            self.state.index_chain_ready(pending_key, wake).await?;
        }
        debug!(
            chain_id = %chain_id,
            step = %step_config.name,
            queue = %worker_cfg.queue,
            "worker task enqueued; chain waiting"
        );
        Ok(())
    }

    /// Handle a sub-chain step: launch child chain, poll completion, or propagate failure.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub(super) async fn advance_chain_sub_chain(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        chain_key: &StateKey,
        pending_key: &StateKey,
        step_idx: usize,
        step_config: &ChainStepConfig,
        chain_config: &ChainConfig,
        chain_state: &mut ChainState,
        step_index_map: &HashMap<String, usize>,
        guard: Box<dyn acteon_state::LockGuard>,
    ) -> Result<(), GatewayError> {
        let StepKind::SubChain(sub_chain_name) = step_config.kind() else {
            unreachable!("advance_chain_sub_chain called on a non-sub-chain step")
        };
        // Look for an existing child chain for this step.
        let existing_child = self
            .find_child_chain_for_step(chain_state, sub_chain_name, step_idx)
            .await?;

        match existing_child {
            None => {
                // No child chain yet — start one.
                let child_id = self
                    .start_sub_chain(chain_state, step_idx, sub_chain_name)
                    .await?;

                chain_state.status = ChainStatus::WaitingSubChain;
                chain_state.updated_at = self.clock.now();
                self.persist_chain_state(chain_key, chain_state, None)
                    .await?;

                // Re-index to poll again in 5 seconds.
                let ready_at = self.clock.now().timestamp_millis() + 5000;
                self.state.index_chain_ready(pending_key, ready_at).await?;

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
                Ok(())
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
                            chain_config,
                            step_idx,
                            &step_result,
                            step_index_map,
                        );

                        if let Some(next_idx) = next_step_idx {
                            chain_state.current_step = next_idx;
                            chain_state
                                .execution_path
                                .push(chain_config.steps[next_idx].name.clone());
                            self.persist_chain_state(chain_key, chain_state, None)
                                .await?;
                            let ready_at =
                                chain_config.steps[next_idx].delay_seconds.map_or(0, |d| {
                                    self.clock.now().timestamp_millis() + (d.cast_signed() * 1000)
                                });
                            self.state.index_chain_ready(pending_key, ready_at).await?;
                        } else {
                            chain_state.status = ChainStatus::Completed;
                            self.persist_chain_state(
                                chain_key,
                                chain_state,
                                self.completed_chain_ttl,
                            )
                            .await?;
                            self.cleanup_pending_chain(namespace, tenant, chain_id)
                                .await?;
                            self.metrics.increment_chains_completed();
                            self.emit_chain_terminal_audit(chain_state, "chain_completed")
                                .await;
                            info!(chain_id = %chain_id, "chain completed successfully");
                        }

                        guard
                            .release()
                            .await
                            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
                        Ok(())
                    }
                    ChainStatus::Failed | ChainStatus::TimedOut | ChainStatus::Cancelled => {
                        // Sub-chain failed — apply step on_failure policy.
                        let error_msg =
                            format!("sub-chain `{sub_chain_name}` {:?}", child_state.status);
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
                                    chain_key,
                                    chain_state,
                                    self.completed_chain_ttl,
                                )
                                .await?;
                                self.cleanup_pending_chain(namespace, tenant, chain_id)
                                    .await?;
                                self.metrics.increment_chains_failed();
                                self.emit_chain_terminal_audit(chain_state, "chain_failed")
                                    .await;
                                warn!(
                                    chain_id = %chain_id,
                                    sub_chain = %sub_chain_name,
                                    "sub-chain failed, aborting parent chain"
                                );
                            }
                            acteon_core::chain::StepFailurePolicy::Skip => {
                                let next_step_idx = Self::resolve_next_step(
                                    chain_config,
                                    step_idx,
                                    &step_result,
                                    step_index_map,
                                );
                                if let Some(next_idx) = next_step_idx {
                                    chain_state.current_step = next_idx;
                                    chain_state.updated_at = self.clock.now();
                                    chain_state
                                        .execution_path
                                        .push(chain_config.steps[next_idx].name.clone());
                                    self.persist_chain_state(chain_key, chain_state, None)
                                        .await?;
                                    let ready_at =
                                        chain_config.steps[next_idx].delay_seconds.map_or(0, |d| {
                                            self.clock.now().timestamp_millis()
                                                + (d.cast_signed() * 1000)
                                        });
                                    self.state.index_chain_ready(pending_key, ready_at).await?;
                                } else {
                                    chain_state.status = ChainStatus::Completed;
                                    chain_state.updated_at = self.clock.now();
                                    self.persist_chain_state(
                                        chain_key,
                                        chain_state,
                                        self.completed_chain_ttl,
                                    )
                                    .await?;
                                    self.cleanup_pending_chain(namespace, tenant, chain_id)
                                        .await?;
                                    self.metrics.increment_chains_completed();
                                    self.emit_chain_terminal_audit(chain_state, "chain_completed")
                                        .await;
                                }
                            }
                            acteon_core::chain::StepFailurePolicy::Dlq => {
                                chain_state.status = ChainStatus::Failed;
                                chain_state.updated_at = self.clock.now();
                                self.persist_chain_state(
                                    chain_key,
                                    chain_state,
                                    self.completed_chain_ttl,
                                )
                                .await?;
                                self.cleanup_pending_chain(namespace, tenant, chain_id)
                                    .await?;
                                self.metrics.increment_chains_failed();
                                self.emit_chain_terminal_audit(chain_state, "chain_failed")
                                    .await;
                            }
                        }

                        guard
                            .release()
                            .await
                            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
                        Ok(())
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
                        self.persist_chain_state(chain_key, chain_state, None)
                            .await?;
                        let ready_at = self.clock.now().timestamp_millis() + 5000;
                        self.state.index_chain_ready(pending_key, ready_at).await?;

                        guard
                            .release()
                            .await
                            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
                        Ok(())
                    }
                }
            }
        }
    }
}
