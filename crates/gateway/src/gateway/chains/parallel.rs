use std::collections::HashMap;
use std::time::Duration;

use tracing::{info, warn};

use acteon_core::chain::WaitState;
use acteon_core::{
    Action, ActionOutcome, ChainConfig, ChainState, ChainStatus, ChainStepConfig, StepKind,
    StepResult, StreamEvent, StreamEventType,
};
use acteon_state::{KeyKind, StateKey};

use crate::error::GatewayError;

use super::{Gateway, chain_step_action_type};

impl Gateway {
    /// Handle a parallel step: resolve sub-step payloads, dispatch concurrently,
    /// aggregate results, and advance the chain.
    ///
    /// Extracted from `advance_chain()` to keep the async state machine smaller
    /// (avoids stack overflows in debug builds).
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub(super) async fn advance_chain_parallel(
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
        let StepKind::Parallel(group) = step_config.kind() else {
            unreachable!("advance_chain_parallel called on a non-parallel step")
        };

        // Detect whether we are resuming after a crash. If `parallel_state` is
        // already set for this step, sub-steps that already have results in
        // `parallel_sub_results` can be skipped.
        let is_resuming = chain_state
            .parallel_state
            .as_ref()
            .is_some_and(|ps| ps.step_index == step_idx);

        if is_resuming {
            let completed = chain_state.parallel_sub_results.len();
            let total = group.steps.len();
            info!(
                chain_id = %chain_id,
                step = %step_config.name,
                completed,
                total,
                "resuming parallel group — dispatching {remaining} pending sub-steps",
                remaining = total - completed,
            );
        }

        // Determine which sub-steps need dispatching (all on first entry,
        // only missing on resumption).
        let decided = self.provider_execution.requires_authority()
            && ((matches!(group.join, acteon_core::chain::ParallelJoinPolicy::Any)
                && chain_state
                    .parallel_sub_results
                    .values()
                    .any(|result| result.success))
                || (matches!(
                    group.on_failure,
                    acteon_core::chain::ParallelFailurePolicy::FailFast
                ) && chain_state
                    .parallel_sub_results
                    .values()
                    .any(|result| !result.success)));
        let retained_pending = match &chain_state.wait_state {
            Some(WaitState::Provider { pending, .. }) => Some(pending),
            _ => None,
        };
        let pending_sub_steps: Vec<&ChainStepConfig> = group
            .steps
            .iter()
            .filter(|s| {
                !chain_state.parallel_sub_results.contains_key(&s.name)
                    && (!decided
                        || retained_pending.is_some_and(|pending| {
                            pending
                                .iter()
                                .any(|call| call.step_path.last() == Some(&s.name))
                        }))
            })
            .collect();

        // --- Per-sub-step dedup keys (only for pending sub-steps) ---
        let dedup_ttl = chain_state.expires_at.map_or(
            Duration::from_secs(86400), // 24h default
            |ea| {
                let remaining = ea - self.clock.now();
                Duration::from_secs(remaining.num_seconds().max(1).cast_unsigned())
            },
        );
        let mut sub_dedup_keys = Vec::with_capacity(pending_sub_steps.len());
        for sub_step in &pending_sub_steps {
            let key = StateKey::new(
                namespace,
                tenant,
                KeyKind::Dedup,
                format!(
                    "chain-step:{chain_id}:{}:{}",
                    step_config.name, sub_step.name
                ),
            );
            self.state
                .check_and_set(&key, "dispatched", Some(dedup_ttl))
                .await?;
            sub_dedup_keys.push(key);
        }

        // --- Persist ParallelExecutionState (only on first entry) ---
        if !is_resuming {
            let parallel_state = acteon_core::chain::ParallelExecutionState {
                step_name: step_config.name.clone(),
                step_index: step_idx,
                sub_steps: group
                    .steps
                    .iter()
                    .map(|s| {
                        (
                            s.name.clone(),
                            acteon_core::chain::ParallelSubStepStatus::Pending,
                        )
                    })
                    .collect(),
                started_at: self.clock.now(),
                expires_at: group.timeout_seconds.map(|secs| {
                    self.clock.now()
                        + chrono::Duration::seconds(i64::try_from(secs).unwrap_or(i64::MAX))
                }),
            };
            chain_state.status = ChainStatus::WaitingParallel;
            chain_state.parallel_state = Some(parallel_state);
            chain_state.updated_at = self.clock.now();
            self.persist_chain_state(chain_key, chain_state, None)
                .await?;
        }

        // Resolve payloads and build futures only for pending sub-steps.
        // `sub_payloads` is indexed in parallel with `pending_sub_steps`.
        let mut sub_payloads: Vec<serde_json::Value> = Vec::with_capacity(pending_sub_steps.len());
        let planned_state = &*chain_state;
        let sub_step_futures: Vec<_> = pending_sub_steps
            .iter()
            .map(|sub_step| {
                let sub_payload = crate::chain::resolve_template(
                    &sub_step.payload_template,
                    &chain_state.origin_action,
                    &chain_state.step_results,
                    &chain_config.steps,
                    chain_id,
                    step_idx,
                    &chain_state.execution_path,
                    &chain_state.parallel_sub_results,
                );
                sub_payloads.push(sub_payload.clone());
                let sub_action = Action::new(
                    namespace,
                    tenant,
                    sub_step.provider.as_str(),
                    &sub_step.action_type,
                    sub_payload,
                );
                let sub_name = sub_step.name.clone();
                async move {
                    let start = self.clock.monotonic();
                    let outcome = self
                        .execute_planned_chain_action(
                            planned_state,
                            &[step_config.name.clone(), sub_name.clone()],
                            1,
                            &sub_action,
                        )
                        .await;
                    (
                        sub_name,
                        outcome,
                        self.clock.monotonic().saturating_sub(start),
                    )
                }
            })
            .collect();

        // Compliance fail-closed (pre-pass): durably record intent for EVERY
        // pending sub-step BEFORE any provider runs. The futures above are lazy
        // (not yet awaited), so a single intent-write failure here aborts the
        // whole group with nothing executed and nothing recorded into
        // `parallel_sub_results`. We drop the per-sub-step dedup claims and
        // re-arm the chain in the ready index so the entire group re-runs on a
        // later tick — giving the parallel path the same all-or-nothing,
        // transient-retry semantics as the sequential step path (rather than
        // recording a sub-step as failed, which is permanent and asymmetric).
        if self.sync_audit_writes() && self.audit.is_some() {
            for (sub_step, sub_payload) in pending_sub_steps.iter().zip(sub_payloads.iter()) {
                let sub_action = Action::new(
                    namespace,
                    tenant,
                    sub_step.provider.as_str(),
                    &sub_step.action_type,
                    sub_payload.clone(),
                );
                if let Err(e) = self
                    .write_step_intent(&sub_action, chain_id, chain_state.caller.as_ref())
                    .await
                {
                    warn!(
                        error = %e,
                        sub_step = %sub_step.name,
                        chain_id = %chain_id,
                        "parallel sub-step intent audit write failed — failing the group closed for retry"
                    );
                    for k in &sub_dedup_keys {
                        let _ = self.state.delete(k).await;
                    }
                    let retry_at =
                        (self.clock.now() + chrono::Duration::seconds(5)).timestamp_millis();
                    let _ = self.state.index_chain_ready(pending_key, retry_at).await;
                    guard
                        .release()
                        .await
                        .map_err(|le| GatewayError::LockFailed(le.to_string()))?;
                    return Err(e);
                }
            }
        }

        // On resumption, honour the original deadline rather than starting a
        // fresh full timeout. Falls back to the configured (or default) value
        // when there is no persisted expiry.
        let group_timeout = if is_resuming {
            chain_state
                .parallel_state
                .as_ref()
                .and_then(|ps| ps.expires_at)
                .map(|ea| {
                    let remaining = ea - self.clock.now();
                    Duration::from_secs(remaining.num_seconds().max(1).cast_unsigned())
                })
        } else {
            None
        }
        .unwrap_or_else(|| {
            group
                .timeout_seconds
                .map_or(Duration::from_secs(300), Duration::from_secs)
        });

        let group_result = acteon_time::timeout(
            self.clock.as_ref(),
            group_timeout,
            self.execute_parallel_group(
                sub_step_futures,
                &group.join,
                &group.on_failure,
                group.max_concurrency,
            ),
        )
        .await;
        let group_result = if group_result.is_err() && self.provider_execution.requires_authority()
        {
            let mut observed = Vec::new();
            for (sub_step, payload) in pending_sub_steps.iter().zip(&sub_payloads) {
                let action = Action::new(
                    namespace,
                    tenant,
                    sub_step.provider.as_str(),
                    &sub_step.action_type,
                    payload.clone(),
                );
                let path = vec![step_config.name.clone(), sub_step.name.clone()];
                let outcome = match self
                    .observe_planned_chain_action(chain_state, &path, 1, &action)
                    .await
                {
                    Ok(Some(outcome)) => outcome,
                    Ok(None) => ActionOutcome::Failed(acteon_core::ActionError {
                        code: "PARALLEL_TIMEOUT_BEFORE_START".into(),
                        message: "Parallel deadline passed without a registered provider attempt"
                            .into(),
                        retryable: false,
                        attempts: 0,
                    }),
                    Err(error) => return Err(GatewayError::ChainError(error.message)),
                };
                observed.push((sub_step.name.clone(), outcome, group_timeout));
            }
            Ok(observed)
        } else {
            group_result
        };
        let Ok(results) = group_result else {
            // Timeout — mark the parent step as failed.
            let now = self.clock.now();
            let parent_result = StepResult {
                step_name: step_config.name.clone(),
                success: false,
                response_body: None,
                error: Some(format!("parallel group timed out after {group_timeout:?}")),
                completed_at: now,
                attempt: None,
                started_at: None,
            };
            chain_state.step_results[step_idx] = Some(parent_result.clone());
            chain_state.status = ChainStatus::Failed;
            chain_state.parallel_state = None;
            chain_state.updated_at = now;
            self.persist_chain_state(chain_key, chain_state, self.completed_chain_ttl)
                .await?;
            self.cleanup_pending_chain(namespace, tenant, chain_id)
                .await?;
            self.metrics.increment_chains_failed();
            // Emit parent step audit + stream events for timeout.
            self.emit_parallel_step_audit(
                chain_state,
                step_config,
                step_idx,
                "chain_step_failed",
                &parent_result,
                group_timeout,
                None,
                None,
            )
            .await;
            self.emit_chain_terminal_audit(chain_state, "chain_failed")
                .await;
            self.emit_stream_event(StreamEvent {
                id: uuid::Uuid::now_v7().to_string(),
                timestamp: now,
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
                timestamp: now,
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
            // Clean up dedup keys.
            for key in &sub_dedup_keys {
                let _ = self.state.delete(key).await;
            }
            guard
                .release()
                .await
                .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
            return Ok(());
        };

        // --- Aggregate results and emit sub-step audit records ---
        let mut merged_body = serde_json::Map::new();
        let mut all_success = true;
        let mut any_success = false;
        let now = self.clock.now();

        // Lookup from sub-step name → index into `pending_sub_steps` / `sub_payloads`
        // (only the freshly-dispatched ones). Used to find the audit payload.
        let pending_index: HashMap<&str, usize> = pending_sub_steps
            .iter()
            .enumerate()
            .map(|(i, s)| (s.name.as_str(), i))
            .collect();

        // Full config lookup for provider info on any sub-step.
        let full_config_index: HashMap<&str, &ChainStepConfig> =
            group.steps.iter().map(|s| (s.name.as_str(), s)).collect();

        // Process freshly-dispatched results.
        let mut pending_provider = Vec::new();
        for (sub_name, outcome, elapsed) in &results {
            if let ActionOutcome::ProviderPending(work) = outcome {
                pending_provider.push(acteon_core::chain::PendingProviderStep {
                    step_path: vec![step_config.name.clone(), sub_name.clone()],
                    provider: full_config_index[sub_name.as_str()].provider.clone(),
                    work: work.clone(),
                });
                continue;
            }
            let (success, body, error) = match outcome {
                ActionOutcome::Executed(resp) => (true, Some(resp.body.clone()), None),
                ActionOutcome::Failed(err) => (false, None, Some(err.message.clone())),
                other => (false, None, Some(format!("{other:?}"))),
            };

            let sub_result = StepResult {
                step_name: sub_name.clone(),
                success,
                response_body: body.clone(),
                error,
                completed_at: now,
                attempt: None,
                started_at: None,
            };
            chain_state
                .parallel_sub_results
                .insert(sub_name.clone(), sub_result.clone());

            // Emit sub-step audit record (only for freshly dispatched steps).
            if let Some(sub_config) = full_config_index.get(sub_name.as_str()) {
                let audit_outcome = if success {
                    "chain_step_completed"
                } else {
                    "chain_step_failed"
                };
                let audit_payload = pending_index
                    .get(sub_name.as_str())
                    .and_then(|&i| sub_payloads.get(i));
                self.emit_parallel_step_audit(
                    chain_state,
                    sub_config,
                    step_idx,
                    audit_outcome,
                    &sub_result,
                    *elapsed,
                    audit_payload,
                    Some(&step_config.name),
                )
                .await;
            }

            if success {
                any_success = true;
                if let Some(b) = body {
                    merged_body.insert(sub_name.clone(), b);
                }
            } else {
                all_success = false;
            }
        }

        // Fold in pre-existing results from a prior run (resumption case).
        // These were already audited in the previous invocation — no new audit
        // records are emitted for them.
        for (sub_name, sr) in &chain_state.parallel_sub_results {
            // Skip results we just processed above (already in merged_body /
            // already counted towards all_success / any_success).
            if results.iter().any(|(name, _, _)| name == sub_name) {
                continue;
            }
            if sr.success {
                any_success = true;
                if let Some(ref b) = sr.response_body {
                    merged_body.insert(sub_name.clone(), b.clone());
                }
            } else {
                all_success = false;
            }
        }

        if !pending_provider.is_empty() {
            let next_poll_at = now + chrono::Duration::seconds(5);
            chain_state.status = ChainStatus::WaitingProvider;
            chain_state.wait_state = Some(WaitState::Provider {
                step_index: step_idx,
                attempt: 1,
                pending: pending_provider,
                next_poll_at,
            });
            chain_state.updated_at = now;
            self.persist_chain_state(chain_key, chain_state, None)
                .await?;
            self.state
                .index_chain_ready(pending_key, next_poll_at.timestamp_millis())
                .await?;
            guard
                .release()
                .await
                .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
            return Ok(());
        }
        chain_state.wait_state = None;

        let parent_success = match group.join {
            acteon_core::chain::ParallelJoinPolicy::All => all_success,
            acteon_core::chain::ParallelJoinPolicy::Any => any_success,
        };

        let parent_result = StepResult {
            step_name: step_config.name.clone(),
            success: parent_success,
            response_body: Some(serde_json::Value::Object(merged_body)),
            error: if parent_success {
                None
            } else {
                Some("one or more parallel sub-steps failed".to_string())
            },
            completed_at: now,
            attempt: None,
            started_at: None,
        };
        chain_state.step_results[step_idx] = Some(parent_result.clone());
        // Clear parallel execution state now that results are collected.
        chain_state.parallel_state = None;
        // Keep a reference to the merged body for the parent audit record so
        // that downstream branching logic can be debugged from the audit trail.
        let parent_audit_payload = parent_result.response_body.clone();

        // Compute an approximate parent-step duration from the max sub-step elapsed.
        let parent_duration = results
            .iter()
            .map(|(_, _, d)| *d)
            .max()
            .unwrap_or(Duration::ZERO);

        if parent_success {
            // Evaluate branches on the parent parallel step.
            let next_step_idx =
                Self::resolve_next_step(chain_config, step_idx, &parent_result, step_index_map);

            if let Some(next_idx) = next_step_idx {
                chain_state.current_step = next_idx;
                chain_state.updated_at = now;
                chain_state
                    .execution_path
                    .push(chain_config.steps[next_idx].name.clone());
                self.persist_chain_state(chain_key, chain_state, None)
                    .await?;
                let ready_at = chain_config.steps[next_idx]
                    .delay_seconds
                    .map_or(0, |d| now.timestamp_millis() + (d.cast_signed() * 1000));
                self.state.index_chain_ready(pending_key, ready_at).await?;
                // Parent step audit + stream events: success, more steps.
                self.emit_parallel_step_audit(
                    chain_state,
                    step_config,
                    step_idx,
                    "chain_step_completed",
                    &parent_result,
                    parent_duration,
                    parent_audit_payload.as_ref(),
                    None,
                )
                .await;
                self.emit_stream_event(StreamEvent {
                    id: uuid::Uuid::now_v7().to_string(),
                    timestamp: now,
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
                chain_state.status = ChainStatus::Completed;
                chain_state.updated_at = now;
                self.persist_chain_state(chain_key, chain_state, self.completed_chain_ttl)
                    .await?;
                self.cleanup_pending_chain(namespace, tenant, chain_id)
                    .await?;
                self.metrics.increment_chains_completed();
                // Parent step audit + stream events: success, chain completed.
                self.emit_parallel_step_audit(
                    chain_state,
                    step_config,
                    step_idx,
                    "chain_step_completed",
                    &parent_result,
                    parent_duration,
                    parent_audit_payload.as_ref(),
                    None,
                )
                .await;
                self.emit_chain_terminal_audit(chain_state, "chain_completed")
                    .await;
                self.emit_stream_event(StreamEvent {
                    id: uuid::Uuid::now_v7().to_string(),
                    timestamp: now,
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
                    timestamp: now,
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
        } else {
            // --- Phase 1.3: Respect parent step on_failure policy ---
            let step_policy = step_config
                .on_failure
                .as_ref()
                .unwrap_or(&acteon_core::chain::StepFailurePolicy::Abort);

            match step_policy {
                acteon_core::chain::StepFailurePolicy::Abort => {
                    chain_state.status = ChainStatus::Failed;
                    chain_state.updated_at = now;
                    self.persist_chain_state(chain_key, chain_state, self.completed_chain_ttl)
                        .await?;
                    self.cleanup_pending_chain(namespace, tenant, chain_id)
                        .await?;
                    self.metrics.increment_chains_failed();
                    self.emit_parallel_step_audit(
                        chain_state,
                        step_config,
                        step_idx,
                        "chain_step_failed",
                        &parent_result,
                        parent_duration,
                        parent_audit_payload.as_ref(),
                        None,
                    )
                    .await;
                    self.emit_chain_terminal_audit(chain_state, "chain_failed")
                        .await;
                    self.emit_stream_event(StreamEvent {
                        id: uuid::Uuid::now_v7().to_string(),
                        timestamp: now,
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
                        timestamp: now,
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
                        "parallel step failed, aborting"
                    );
                }
                acteon_core::chain::StepFailurePolicy::Skip => {
                    let next_step_idx = Self::resolve_next_step(
                        chain_config,
                        step_idx,
                        &parent_result,
                        step_index_map,
                    );

                    if let Some(next_idx) = next_step_idx {
                        chain_state.current_step = next_idx;
                        chain_state.updated_at = now;
                        chain_state
                            .execution_path
                            .push(chain_config.steps[next_idx].name.clone());
                        self.persist_chain_state(chain_key, chain_state, None)
                            .await?;
                        let ready_at = chain_config.steps[next_idx]
                            .delay_seconds
                            .map_or(0, |d| now.timestamp_millis() + (d.cast_signed() * 1000));
                        self.state.index_chain_ready(pending_key, ready_at).await?;
                        self.emit_parallel_step_audit(
                            chain_state,
                            step_config,
                            step_idx,
                            "chain_step_skipped",
                            &parent_result,
                            parent_duration,
                            parent_audit_payload.as_ref(),
                            None,
                        )
                        .await;
                        self.emit_stream_event(StreamEvent {
                            id: uuid::Uuid::now_v7().to_string(),
                            timestamp: now,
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
                        self.persist_chain_state(chain_key, chain_state, self.completed_chain_ttl)
                            .await?;
                        self.cleanup_pending_chain(namespace, tenant, chain_id)
                            .await?;
                        self.metrics.increment_chains_completed();
                        self.emit_parallel_step_audit(
                            chain_state,
                            step_config,
                            step_idx,
                            "chain_step_skipped",
                            &parent_result,
                            parent_duration,
                            parent_audit_payload.as_ref(),
                            None,
                        )
                        .await;
                        self.emit_chain_terminal_audit(chain_state, "chain_completed")
                            .await;
                        self.emit_stream_event(StreamEvent {
                            id: uuid::Uuid::now_v7().to_string(),
                            timestamp: now,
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
                            timestamp: now,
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
                    // Push a synthetic action representing the parallel step to the DLQ.
                    if let Some(ref dlq) = self.dlq {
                        let dlq_action = Action::new(
                            namespace,
                            tenant,
                            step_config.provider.as_str(),
                            &step_config.action_type,
                            parent_result
                                .response_body
                                .clone()
                                .unwrap_or(serde_json::Value::Null),
                        );
                        if dlq
                            .push(
                                dlq_action,
                                parent_result.error.clone().unwrap_or_default(),
                                1,
                            )
                            .await
                            .is_err()
                        {
                            tracing::error!(
                                "failed action was not retained in dead-letter storage"
                            );
                        }
                    }
                    chain_state.status = ChainStatus::Failed;
                    chain_state.updated_at = now;
                    self.persist_chain_state(chain_key, chain_state, self.completed_chain_ttl)
                        .await?;
                    self.cleanup_pending_chain(namespace, tenant, chain_id)
                        .await?;
                    self.metrics.increment_chains_failed();
                    self.emit_parallel_step_audit(
                        chain_state,
                        step_config,
                        step_idx,
                        "chain_step_failed",
                        &parent_result,
                        parent_duration,
                        parent_audit_payload.as_ref(),
                        None,
                    )
                    .await;
                    self.emit_chain_terminal_audit(chain_state, "chain_failed")
                        .await;
                    self.emit_stream_event(StreamEvent {
                        id: uuid::Uuid::now_v7().to_string(),
                        timestamp: now,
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
                        timestamp: now,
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

        // Clean up dedup keys after results have been persisted.
        for key in &sub_dedup_keys {
            let _ = self.state.delete(key).await;
        }

        guard
            .release()
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
        Ok(())
    }

    /// Execute a group of parallel sub-step futures according to join and failure policies.
    ///
    /// - `All` + `FailFast`: runs all concurrently, but short-circuits on the first failure
    ///   (remaining futures are dropped/cancelled).
    /// - `All` + `BestEffort`: runs all concurrently, collects all results regardless of failures.
    /// - `Any`: returns as soon as the first success arrives (remaining futures are cancelled).
    ///
    /// When `max_concurrency` is `Some(n)`, at most `n` sub-steps execute at a time
    /// (bounded via `buffer_unordered`).
    async fn execute_parallel_group<F>(
        &self,
        futures: Vec<F>,
        join_policy: &acteon_core::chain::ParallelJoinPolicy,
        failure_policy: &acteon_core::chain::ParallelFailurePolicy,
        max_concurrency: Option<usize>,
    ) -> Vec<(String, ActionOutcome, Duration)>
    where
        F: std::future::Future<Output = (String, ActionOutcome, Duration)> + Send,
    {
        use acteon_core::chain::{ParallelFailurePolicy, ParallelJoinPolicy};
        use futures::stream::StreamExt;

        let concurrency = max_concurrency.unwrap_or(futures.len()).max(1);

        if self.provider_execution.requires_authority() {
            let mut work = futures.into_iter();
            let mut results = Vec::new();
            loop {
                let wave: Vec<_> = work.by_ref().take(concurrency).collect();
                if wave.is_empty() {
                    break;
                }
                let completed = futures::future::join_all(wave).await;
                let stop = (matches!(join_policy, ParallelJoinPolicy::Any)
                    && completed
                        .iter()
                        .any(|(_, outcome, _)| matches!(outcome, ActionOutcome::Executed(_))))
                    || (matches!(failure_policy, ParallelFailurePolicy::FailFast)
                        && completed
                            .iter()
                            .any(|(_, outcome, _)| matches!(outcome, ActionOutcome::Failed(_))));
                results.extend(completed);
                if stop {
                    break;
                }
            }
            return results;
        }

        match (join_policy, failure_policy) {
            (
                ParallelJoinPolicy::All,
                ParallelFailurePolicy::BestEffort | ParallelFailurePolicy::FailFast,
            ) => {
                let is_fail_fast = matches!(failure_policy, ParallelFailurePolicy::FailFast);
                let mut stream = futures::stream::iter(futures).buffer_unordered(concurrency);
                let mut results = Vec::new();

                while let Some(result) = stream.next().await {
                    let failed = matches!(&result.1, ActionOutcome::Failed(_));
                    results.push(result);
                    if is_fail_fast && failed {
                        break;
                    }
                }
                results
            }
            (ParallelJoinPolicy::Any, _) => {
                let mut stream = futures::stream::iter(futures).buffer_unordered(concurrency);
                let mut results = Vec::new();

                while let Some(result) = stream.next().await {
                    let succeeded = matches!(&result.1, ActionOutcome::Executed(_));
                    results.push(result);
                    if succeeded {
                        break;
                    }
                }
                results
            }
        }
    }
}
