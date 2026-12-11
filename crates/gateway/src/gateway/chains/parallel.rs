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

/// Shared immutable context for advancing a parallel chain step.
struct ParallelStepCtx<'a> {
    namespace: &'a str,
    tenant: &'a str,
    chain_id: &'a str,
    chain_key: &'a StateKey,
    pending_key: &'a StateKey,
    step_idx: usize,
    step_config: &'a ChainStepConfig,
    chain_config: &'a ChainConfig,
    step_index_map: &'a HashMap<String, usize>,
}

/// Aggregated outcomes from executing a parallel group's sub-steps.
struct ParallelAggregation {
    merged_body: serde_json::Map<String, serde_json::Value>,
    all_success: bool,
    any_success: bool,
    pending_provider: Vec<acteon_core::chain::PendingProviderStep>,
}

impl Gateway {
    /// Handle a parallel step: resolve sub-step payloads, dispatch concurrently,
    /// aggregate results, and advance the chain.
    ///
    /// Extracted from `advance_chain()` to keep the async state machine smaller
    /// (avoids stack overflows in debug builds).
    #[allow(clippy::too_many_arguments)]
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
        let ctx = ParallelStepCtx {
            namespace,
            tenant,
            chain_id,
            chain_key,
            pending_key,
            step_idx,
            step_config,
            chain_config,
            step_index_map,
        };
        let StepKind::Parallel(group) = step_config.kind() else {
            unreachable!("advance_chain_parallel called on a non-parallel step")
        };

        let result = self
            .advance_chain_parallel_inner(&ctx, group, chain_state)
            .await;
        if result.is_ok() {
            guard
                .release()
                .await
                .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
        } else {
            let _ = guard.release().await;
        }
        result
    }

    async fn advance_chain_parallel_inner(
        &self,
        ctx: &ParallelStepCtx<'_>,
        group: &acteon_core::chain::ParallelStepGroup,
        chain_state: &mut ChainState,
    ) -> Result<(), GatewayError> {
        let is_resuming = chain_state
            .parallel_state
            .as_ref()
            .is_some_and(|ps| ps.step_index == ctx.step_idx);
        if is_resuming {
            let completed = chain_state.parallel_sub_results.len();
            let total = group.steps.len();
            info!(
                chain_id = %ctx.chain_id,
                step = %ctx.step_config.name,
                completed,
                total,
                "resuming parallel group — dispatching {remaining} pending sub-steps",
                remaining = total - completed,
            );
        }

        let pending_sub_steps = self.select_pending_parallel_sub_steps(group, chain_state);
        let sub_dedup_keys = self
            .claim_parallel_sub_step_dedup_keys(ctx, chain_state, &pending_sub_steps)
            .await?;

        if !is_resuming {
            self.init_parallel_execution_state(ctx, group, chain_state)
                .await?;
        }

        let sub_payloads =
            Self::resolve_parallel_sub_payloads(ctx, chain_state, &pending_sub_steps);
        self.write_parallel_sub_step_intents(
            ctx,
            chain_state,
            &pending_sub_steps,
            &sub_payloads,
            &sub_dedup_keys,
        )
        .await?;

        let group_timeout = self.resolve_parallel_group_timeout(is_resuming, group, chain_state);
        let Ok(results) = self
            .run_parallel_sub_steps(
                ctx,
                group,
                chain_state,
                &pending_sub_steps,
                &sub_payloads,
                group_timeout,
            )
            .await?
        else {
            return self
                .handle_parallel_group_timeout(ctx, chain_state, group_timeout, &sub_dedup_keys)
                .await;
        };

        let now = self.clock.now();
        let aggregation = self
            .aggregate_parallel_results(
                ctx,
                group,
                chain_state,
                &pending_sub_steps,
                &sub_payloads,
                &results,
                now,
            )
            .await;

        if !aggregation.pending_provider.is_empty() {
            return self
                .park_parallel_waiting_provider(ctx, chain_state, aggregation.pending_provider, now)
                .await;
        }
        chain_state.wait_state = None;

        self.finalize_parallel_step(ctx, group, chain_state, aggregation, &results, now)
            .await?;

        // Clean up dedup keys after results have been persisted.
        for key in &sub_dedup_keys {
            let _ = self.state.delete(key).await;
        }
        Ok(())
    }

    /// Determine which sub-steps need dispatching (all on first entry,
    /// only missing on resumption).
    fn select_pending_parallel_sub_steps<'a>(
        &self,
        group: &'a acteon_core::chain::ParallelStepGroup,
        chain_state: &ChainState,
    ) -> Vec<&'a ChainStepConfig> {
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
        group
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
            .collect()
    }

    async fn claim_parallel_sub_step_dedup_keys(
        &self,
        ctx: &ParallelStepCtx<'_>,
        chain_state: &ChainState,
        pending_sub_steps: &[&ChainStepConfig],
    ) -> Result<Vec<StateKey>, GatewayError> {
        let dedup_ttl = chain_state.expires_at.map_or(
            Duration::from_hours(24), // 24h default
            |ea| {
                let remaining = ea - self.clock.now();
                Duration::from_secs(remaining.num_seconds().max(1).cast_unsigned())
            },
        );
        let mut sub_dedup_keys = Vec::with_capacity(pending_sub_steps.len());
        for sub_step in pending_sub_steps {
            let key = StateKey::new(
                ctx.namespace,
                ctx.tenant,
                KeyKind::Dedup,
                format!(
                    "chain-step:{}:{}:{}",
                    ctx.chain_id, ctx.step_config.name, sub_step.name
                ),
            );
            self.state
                .check_and_set(&key, "dispatched", Some(dedup_ttl))
                .await?;
            sub_dedup_keys.push(key);
        }
        Ok(sub_dedup_keys)
    }

    async fn init_parallel_execution_state(
        &self,
        ctx: &ParallelStepCtx<'_>,
        group: &acteon_core::chain::ParallelStepGroup,
        chain_state: &mut ChainState,
    ) -> Result<(), GatewayError> {
        let parallel_state = acteon_core::chain::ParallelExecutionState {
            step_name: ctx.step_config.name.clone(),
            step_index: ctx.step_idx,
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
        self.persist_chain_state(ctx.chain_key, chain_state, None)
            .await
    }

    fn resolve_parallel_sub_payloads(
        ctx: &ParallelStepCtx<'_>,
        chain_state: &ChainState,
        pending_sub_steps: &[&ChainStepConfig],
    ) -> Vec<serde_json::Value> {
        pending_sub_steps
            .iter()
            .map(|sub_step| {
                crate::chain::resolve_template(
                    &sub_step.payload_template,
                    &chain_state.origin_action,
                    &chain_state.step_results,
                    &ctx.chain_config.steps,
                    ctx.chain_id,
                    ctx.step_idx,
                    &chain_state.execution_path,
                    &chain_state.parallel_sub_results,
                )
            })
            .collect()
    }

    /// Compliance fail-closed pre-pass: durably record intent for EVERY
    /// pending sub-step before any provider runs.
    async fn write_parallel_sub_step_intents(
        &self,
        ctx: &ParallelStepCtx<'_>,
        chain_state: &ChainState,
        pending_sub_steps: &[&ChainStepConfig],
        sub_payloads: &[serde_json::Value],
        sub_dedup_keys: &[StateKey],
    ) -> Result<(), GatewayError> {
        if !(self.sync_audit_writes() && self.audit.is_some()) {
            return Ok(());
        }
        for (sub_step, sub_payload) in pending_sub_steps.iter().zip(sub_payloads.iter()) {
            let sub_action = Action::new(
                ctx.namespace,
                ctx.tenant,
                sub_step.provider.as_str(),
                &sub_step.action_type,
                sub_payload.clone(),
            );
            if let Err(e) = self
                .write_step_intent(&sub_action, ctx.chain_id, chain_state.caller.as_ref())
                .await
            {
                warn!(
                    error = %e,
                    sub_step = %sub_step.name,
                    chain_id = %ctx.chain_id,
                    "parallel sub-step intent audit write failed — failing the group closed for retry"
                );
                for k in sub_dedup_keys {
                    let _ = self.state.delete(k).await;
                }
                let retry_at = (self.clock.now() + chrono::Duration::seconds(5)).timestamp_millis();
                let _ = self
                    .state
                    .index_chain_ready(ctx.pending_key, retry_at)
                    .await;
                return Err(e);
            }
        }
        Ok(())
    }

    fn resolve_parallel_group_timeout(
        &self,
        is_resuming: bool,
        group: &acteon_core::chain::ParallelStepGroup,
        chain_state: &ChainState,
    ) -> Duration {
        if is_resuming {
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
        })
    }

    async fn run_parallel_sub_steps(
        &self,
        ctx: &ParallelStepCtx<'_>,
        group: &acteon_core::chain::ParallelStepGroup,
        chain_state: &ChainState,
        pending_sub_steps: &[&ChainStepConfig],
        sub_payloads: &[serde_json::Value],
        group_timeout: Duration,
    ) -> Result<Result<Vec<(String, ActionOutcome, Duration)>, ()>, GatewayError> {
        let sub_step_futures: Vec<_> = pending_sub_steps
            .iter()
            .zip(sub_payloads.iter())
            .map(|(sub_step, sub_payload)| {
                let sub_action = Action::new(
                    ctx.namespace,
                    ctx.tenant,
                    sub_step.provider.as_str(),
                    &sub_step.action_type,
                    sub_payload.clone(),
                );
                let sub_name = sub_step.name.clone();
                async move {
                    let start = self.clock.monotonic();
                    let outcome = self
                        .execute_planned_chain_action(
                            chain_state,
                            &[ctx.step_config.name.clone(), sub_name.clone()],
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
        match group_result {
            Ok(results) => Ok(Ok(results)),
            Err(_) if self.provider_execution.requires_authority() => Ok(Ok(self
                .observe_parallel_timeout_authority(
                    ctx,
                    chain_state,
                    pending_sub_steps,
                    sub_payloads,
                    group_timeout,
                )
                .await?)),
            Err(_) => Ok(Err(())),
        }
    }

    async fn handle_parallel_group_timeout(
        &self,
        ctx: &ParallelStepCtx<'_>,
        chain_state: &mut ChainState,
        group_timeout: Duration,
        sub_dedup_keys: &[StateKey],
    ) -> Result<(), GatewayError> {
        let now = self.clock.now();
        let parent_result = StepResult {
            step_name: ctx.step_config.name.clone(),
            success: false,
            response_body: None,
            error: Some(format!("parallel group timed out after {group_timeout:?}")),
            completed_at: now,
            attempt: None,
            started_at: None,
        };
        chain_state.step_results[ctx.step_idx] = Some(parent_result.clone());
        chain_state.parallel_state = None;
        self.fail_parallel_chain(ctx, chain_state, &parent_result, group_timeout, None, now)
            .await?;
        for key in sub_dedup_keys {
            let _ = self.state.delete(key).await;
        }
        Ok(())
    }

    async fn park_parallel_waiting_provider(
        &self,
        ctx: &ParallelStepCtx<'_>,
        chain_state: &mut ChainState,
        pending_provider: Vec<acteon_core::chain::PendingProviderStep>,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), GatewayError> {
        let next_poll_at = now + chrono::Duration::seconds(5);
        chain_state.status = ChainStatus::WaitingProvider;
        chain_state.wait_state = Some(WaitState::Provider {
            step_index: ctx.step_idx,
            attempt: 1,
            pending: pending_provider,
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

    async fn finalize_parallel_step(
        &self,
        ctx: &ParallelStepCtx<'_>,
        group: &acteon_core::chain::ParallelStepGroup,
        chain_state: &mut ChainState,
        aggregation: ParallelAggregation,
        results: &[(String, ActionOutcome, Duration)],
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), GatewayError> {
        let parent_success = match group.join {
            acteon_core::chain::ParallelJoinPolicy::All => aggregation.all_success,
            acteon_core::chain::ParallelJoinPolicy::Any => aggregation.any_success,
        };

        let parent_result = StepResult {
            step_name: ctx.step_config.name.clone(),
            success: parent_success,
            response_body: Some(serde_json::Value::Object(aggregation.merged_body)),
            error: if parent_success {
                None
            } else {
                Some("one or more parallel sub-steps failed".to_string())
            },
            completed_at: now,
            attempt: None,
            started_at: None,
        };
        chain_state.step_results[ctx.step_idx] = Some(parent_result.clone());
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
            self.advance_or_complete_parallel_step(
                ctx,
                chain_state,
                &parent_result,
                parent_duration,
                parent_audit_payload.as_ref(),
                now,
                "chain_step_completed",
                true,
            )
            .await
        } else {
            self.handle_parallel_step_failure(
                ctx,
                chain_state,
                &parent_result,
                parent_duration,
                parent_audit_payload.as_ref(),
                now,
            )
            .await
        }
    }

    /// When a parallel group times out under execution authority, observe any
    /// already-registered provider attempts before declaring sub-steps failed.
    async fn observe_parallel_timeout_authority(
        &self,
        ctx: &ParallelStepCtx<'_>,
        chain_state: &ChainState,
        pending_sub_steps: &[&ChainStepConfig],
        sub_payloads: &[serde_json::Value],
        group_timeout: Duration,
    ) -> Result<Vec<(String, ActionOutcome, Duration)>, GatewayError> {
        let mut observed = Vec::new();
        for (sub_step, payload) in pending_sub_steps.iter().zip(sub_payloads) {
            let action = Action::new(
                ctx.namespace,
                ctx.tenant,
                sub_step.provider.as_str(),
                &sub_step.action_type,
                payload.clone(),
            );
            let path = vec![ctx.step_config.name.clone(), sub_step.name.clone()];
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
    }

    /// Process freshly-dispatched sub-step results, emit their audit records,
    /// and fold in pre-existing results from a prior run (resumption case).
    #[allow(clippy::too_many_arguments)]
    async fn aggregate_parallel_results(
        &self,
        ctx: &ParallelStepCtx<'_>,
        group: &acteon_core::chain::ParallelStepGroup,
        chain_state: &mut ChainState,
        pending_sub_steps: &[&ChainStepConfig],
        sub_payloads: &[serde_json::Value],
        results: &[(String, ActionOutcome, Duration)],
        now: chrono::DateTime<chrono::Utc>,
    ) -> ParallelAggregation {
        let mut merged_body = serde_json::Map::new();
        let mut all_success = true;
        let mut any_success = false;

        let pending_index: HashMap<&str, usize> = pending_sub_steps
            .iter()
            .enumerate()
            .map(|(i, s)| (s.name.as_str(), i))
            .collect();

        let full_config_index: HashMap<&str, &ChainStepConfig> =
            group.steps.iter().map(|s| (s.name.as_str(), s)).collect();

        let mut pending_provider = Vec::new();
        for (sub_name, outcome, elapsed) in results {
            if let ActionOutcome::ProviderPending(work) = outcome {
                pending_provider.push(acteon_core::chain::PendingProviderStep {
                    step_path: vec![ctx.step_config.name.clone(), sub_name.clone()],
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
                    ctx.step_idx,
                    audit_outcome,
                    &sub_result,
                    *elapsed,
                    audit_payload,
                    Some(&ctx.step_config.name),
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

        ParallelAggregation {
            merged_body,
            all_success,
            any_success,
            pending_provider,
        }
    }

    /// Evaluate branches on a completed (or skipped) parallel step and either
    /// advance to the next step or mark the chain completed.
    #[allow(clippy::too_many_arguments)]
    async fn advance_or_complete_parallel_step(
        &self,
        ctx: &ParallelStepCtx<'_>,
        chain_state: &mut ChainState,
        parent_result: &StepResult,
        parent_duration: Duration,
        parent_audit_payload: Option<&serde_json::Value>,
        now: chrono::DateTime<chrono::Utc>,
        step_audit_outcome: &str,
        step_success: bool,
    ) -> Result<(), GatewayError> {
        let next_step_idx = Self::resolve_next_step(
            ctx.chain_config,
            ctx.step_idx,
            parent_result,
            ctx.step_index_map,
        );

        if let Some(next_idx) = next_step_idx {
            chain_state.current_step = next_idx;
            chain_state.updated_at = now;
            chain_state
                .execution_path
                .push(ctx.chain_config.steps[next_idx].name.clone());
            self.persist_chain_state(ctx.chain_key, chain_state, None)
                .await?;
            let ready_at = ctx.chain_config.steps[next_idx]
                .delay_seconds
                .map_or(0, |d| now.timestamp_millis() + (d.cast_signed() * 1000));
            self.state
                .index_chain_ready(ctx.pending_key, ready_at)
                .await?;
            self.emit_parallel_step_audit(
                chain_state,
                ctx.step_config,
                ctx.step_idx,
                step_audit_outcome,
                parent_result,
                parent_duration,
                parent_audit_payload,
                None,
            )
            .await;
            self.emit_parallel_step_stream_event(
                ctx,
                chain_state,
                now,
                step_success,
                Some(ctx.chain_config.steps[next_idx].name.clone()),
            );
        } else {
            chain_state.status = ChainStatus::Completed;
            chain_state.updated_at = now;
            self.persist_chain_state(ctx.chain_key, chain_state, self.completed_chain_ttl)
                .await?;
            self.cleanup_pending_chain(ctx.namespace, ctx.tenant, ctx.chain_id)
                .await?;
            self.metrics.increment_chains_completed();
            self.emit_parallel_step_audit(
                chain_state,
                ctx.step_config,
                ctx.step_idx,
                step_audit_outcome,
                parent_result,
                parent_duration,
                parent_audit_payload,
                None,
            )
            .await;
            self.emit_chain_terminal_audit(chain_state, "chain_completed")
                .await;
            self.emit_parallel_step_stream_event(ctx, chain_state, now, step_success, None);
            self.emit_parallel_chain_completed_event(ctx, chain_state, now, "completed");
            if step_success {
                info!(chain_id = %ctx.chain_id, "chain completed successfully");
            }
        }
        Ok(())
    }

    /// Apply the parent parallel step's `on_failure` policy (`Abort`, `Skip`, or `Dlq`).
    async fn handle_parallel_step_failure(
        &self,
        ctx: &ParallelStepCtx<'_>,
        chain_state: &mut ChainState,
        parent_result: &StepResult,
        parent_duration: Duration,
        parent_audit_payload: Option<&serde_json::Value>,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), GatewayError> {
        let step_policy = ctx
            .step_config
            .on_failure
            .as_ref()
            .unwrap_or(&acteon_core::chain::StepFailurePolicy::Abort);

        match step_policy {
            acteon_core::chain::StepFailurePolicy::Abort => {
                self.fail_parallel_chain(
                    ctx,
                    chain_state,
                    parent_result,
                    parent_duration,
                    parent_audit_payload,
                    now,
                )
                .await?;
                warn!(
                    chain_id = %ctx.chain_id,
                    step = %ctx.step_config.name,
                    "parallel step failed, aborting"
                );
            }
            acteon_core::chain::StepFailurePolicy::Skip => {
                self.advance_or_complete_parallel_step(
                    ctx,
                    chain_state,
                    parent_result,
                    parent_duration,
                    parent_audit_payload,
                    now,
                    "chain_step_skipped",
                    false,
                )
                .await?;
            }
            acteon_core::chain::StepFailurePolicy::Dlq => {
                if let Some(ref dlq) = self.dlq {
                    let dlq_action = Action::new(
                        ctx.namespace,
                        ctx.tenant,
                        ctx.step_config.provider.as_str(),
                        &ctx.step_config.action_type,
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
                        tracing::error!("failed action was not retained in dead-letter storage");
                    }
                }
                self.fail_parallel_chain(
                    ctx,
                    chain_state,
                    parent_result,
                    parent_duration,
                    parent_audit_payload,
                    now,
                )
                .await?;
            }
        }
        Ok(())
    }

    /// Persist terminal chain failure, clean up pending state, and emit audit + stream events.
    async fn fail_parallel_chain(
        &self,
        ctx: &ParallelStepCtx<'_>,
        chain_state: &mut ChainState,
        parent_result: &StepResult,
        duration: Duration,
        audit_payload: Option<&serde_json::Value>,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), GatewayError> {
        chain_state.status = ChainStatus::Failed;
        chain_state.updated_at = now;
        self.persist_chain_state(ctx.chain_key, chain_state, self.completed_chain_ttl)
            .await?;
        self.cleanup_pending_chain(ctx.namespace, ctx.tenant, ctx.chain_id)
            .await?;
        self.metrics.increment_chains_failed();
        self.emit_parallel_step_audit(
            chain_state,
            ctx.step_config,
            ctx.step_idx,
            "chain_step_failed",
            parent_result,
            duration,
            audit_payload,
            None,
        )
        .await;
        self.emit_chain_terminal_audit(chain_state, "chain_failed")
            .await;
        self.emit_parallel_step_stream_event(ctx, chain_state, now, false, None);
        self.emit_parallel_chain_completed_event(ctx, chain_state, now, "failed");
        Ok(())
    }

    /// Emit a `ChainStepCompleted` stream event for a parallel parent step.
    fn emit_parallel_step_stream_event(
        &self,
        ctx: &ParallelStepCtx<'_>,
        chain_state: &ChainState,
        now: chrono::DateTime<chrono::Utc>,
        success: bool,
        next_step: Option<String>,
    ) {
        self.emit_stream_event(StreamEvent {
            id: uuid::Uuid::now_v7().to_string(),
            timestamp: now,
            event_type: StreamEventType::ChainStepCompleted {
                chain_id: ctx.chain_id.to_string(),
                step_name: ctx.step_config.name.clone(),
                step_index: ctx.step_idx,
                success,
                next_step,
            },
            namespace: ctx.namespace.to_string(),
            tenant: ctx.tenant.to_string(),
            action_type: Some(chain_step_action_type(ctx.step_config)),
            action_id: Some(chain_state.origin_action.id.to_string()),
        });
    }

    /// Emit a `ChainCompleted` stream event for a terminal parallel chain transition.
    fn emit_parallel_chain_completed_event(
        &self,
        ctx: &ParallelStepCtx<'_>,
        chain_state: &ChainState,
        now: chrono::DateTime<chrono::Utc>,
        status: &str,
    ) {
        self.emit_stream_event(StreamEvent {
            id: uuid::Uuid::now_v7().to_string(),
            timestamp: now,
            event_type: StreamEventType::ChainCompleted {
                chain_id: ctx.chain_id.to_string(),
                status: status.to_string(),
                execution_path: chain_state.execution_path.clone(),
            },
            namespace: ctx.namespace.to_string(),
            tenant: ctx.tenant.to_string(),
            action_type: Some(chain_state.chain_name.clone()),
            action_id: Some(chain_state.origin_action.id.to_string()),
        });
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
