//! Step outcome handling (success, retry, abort, skip, DLQ, unexpected) extracted
//! from `advance.rs` to keep `advance_chain()`'s async state machine small.

use std::collections::HashMap;
use std::time::Duration;

use chrono::{DateTime, Utc};
use tracing::{info, warn};

use acteon_core::{
    Action, ActionOutcome, ChainConfig, ChainState, ChainStatus, ChainStepConfig, StepResult,
    StreamEvent, StreamEventType,
};
use acteon_state::{KeyKind, StateKey};

use crate::error::GatewayError;

use super::{Gateway, chain_step_action_type};

/// Context shared across outcome-handling helpers for a single chain step execution.
pub(super) struct StepOutcomeContext<'a> {
    pub namespace: &'a str,
    pub tenant: &'a str,
    pub chain_id: &'a str,
    pub chain_key: &'a StateKey,
    pub pending_key: &'a StateKey,
    pub step_idx: usize,
    pub step_config: &'a ChainStepConfig,
    pub chain_config: &'a ChainConfig,
    pub step_index_map: &'a HashMap<String, usize>,
    pub step_payload: &'a serde_json::Value,
    pub step_started_at: DateTime<Utc>,
    pub step_duration: Duration,
    pub now: DateTime<Utc>,
}

/// Whether `advance_chain` should continue to post-step cleanup or return early
/// (when a retry was scheduled).
pub(super) enum OutcomeDisposition {
    Continue,
    RetryScheduled,
}

impl Gateway {
    /// Persist and audit the outcome of a direct-provider or dispatch chain step.
    pub(super) async fn handle_chain_step_outcome(
        &self,
        ctx: &StepOutcomeContext<'_>,
        chain_state: &mut ChainState,
        step_action: Action,
        outcome: &ActionOutcome,
    ) -> Result<OutcomeDisposition, GatewayError> {
        let current_attempt = if ctx.step_idx < chain_state.step_attempts.len() {
            chain_state.step_attempts[ctx.step_idx]
        } else {
            1
        };

        match outcome {
            ActionOutcome::Executed(resp) => {
                self.handle_step_executed(ctx, chain_state, current_attempt, resp)
                    .await?;
                Ok(OutcomeDisposition::Continue)
            }
            ActionOutcome::Failed(err) => {
                self.handle_step_failed(ctx, chain_state, current_attempt, step_action, err)
                    .await
            }
            _ => {
                self.handle_step_unexpected(ctx, chain_state, outcome)
                    .await?;
                Ok(OutcomeDisposition::Continue)
            }
        }
    }

    async fn handle_step_executed(
        &self,
        ctx: &StepOutcomeContext<'_>,
        chain_state: &mut ChainState,
        current_attempt: u32,
        resp: &acteon_core::ProviderResponse,
    ) -> Result<(), GatewayError> {
        // Record successful attempt in history.
        if ctx.step_idx < chain_state.step_history.len() {
            chain_state.step_history[ctx.step_idx].push(acteon_core::chain::StepAttempt {
                attempt: current_attempt,
                started_at: ctx.step_started_at,
                completed_at: ctx.now,
                success: true,
                response_body: Some(resp.body.clone()),
                error: None,
                duration_ms: ctx.step_duration.as_millis().try_into().unwrap_or(u64::MAX),
            });
        }

        let step_result = StepResult {
            step_name: ctx.step_config.name.clone(),
            success: true,
            response_body: Some(resp.body.clone()),
            error: None,
            completed_at: ctx.now,
            attempt: Some(current_attempt),
            started_at: Some(ctx.step_started_at),
        };
        chain_state.step_results[ctx.step_idx] = Some(step_result.clone());

        // Determine next step using branch evaluation.
        let next_step_idx = Self::resolve_next_step(
            ctx.chain_config,
            ctx.step_idx,
            &step_result,
            ctx.step_index_map,
        );

        if let Some(next_idx) = next_step_idx {
            self.advance_to_next_step(ctx, chain_state, &step_result, next_idx)
                .await
        } else {
            self.complete_chain_after_step(ctx, chain_state, &step_result)
                .await
        }
    }

    async fn advance_to_next_step(
        &self,
        ctx: &StepOutcomeContext<'_>,
        chain_state: &mut ChainState,
        step_result: &StepResult,
        next_idx: usize,
    ) -> Result<(), GatewayError> {
        // Advance to the next step (may be non-sequential for branching).
        chain_state.current_step = next_idx;
        chain_state.updated_at = ctx.now;
        chain_state
            .execution_path
            .push(ctx.chain_config.steps[next_idx].name.clone());
        self.persist_chain_state(ctx.chain_key, chain_state, None)
            .await?;
        let ready_at = ctx.chain_config.steps[next_idx]
            .delay_seconds
            .map_or(0, |d| ctx.now.timestamp_millis() + (d.cast_signed() * 1000));
        self.state
            .index_chain_ready(ctx.pending_key, ready_at)
            .await?;
        // step success, more steps
        self.emit_chain_step_audit(
            chain_state,
            ctx.step_config,
            ctx.step_idx,
            "chain_step_completed",
            step_result,
            ctx.step_duration,
            Some(ctx.step_payload),
        )
        .await;
        self.emit_stream_event(StreamEvent {
            id: uuid::Uuid::now_v7().to_string(),
            timestamp: self.clock.now(),
            event_type: StreamEventType::ChainStepCompleted {
                chain_id: ctx.chain_id.to_string(),
                step_name: ctx.step_config.name.clone(),
                step_index: ctx.step_idx,
                success: true,
                next_step: Some(ctx.chain_config.steps[next_idx].name.clone()),
            },
            namespace: ctx.namespace.to_string(),
            tenant: ctx.tenant.to_string(),
            action_type: Some(chain_step_action_type(ctx.step_config)),
            action_id: Some(chain_state.origin_action.id.to_string()),
        });
        Ok(())
    }

    async fn complete_chain_after_step(
        &self,
        ctx: &StepOutcomeContext<'_>,
        chain_state: &mut ChainState,
        step_result: &StepResult,
    ) -> Result<(), GatewayError> {
        // Chain completed successfully.
        chain_state.status = ChainStatus::Completed;
        chain_state.updated_at = ctx.now;
        self.persist_chain_state(ctx.chain_key, chain_state, self.completed_chain_ttl)
            .await?;
        self.cleanup_pending_chain(ctx.namespace, ctx.tenant, ctx.chain_id)
            .await?;
        self.metrics.increment_chains_completed();
        // step success, chain completed
        self.emit_chain_step_audit(
            chain_state,
            ctx.step_config,
            ctx.step_idx,
            "chain_step_completed",
            step_result,
            ctx.step_duration,
            Some(ctx.step_payload),
        )
        .await;
        self.emit_chain_terminal_audit(chain_state, "chain_completed")
            .await;
        self.emit_stream_event(StreamEvent {
            id: uuid::Uuid::now_v7().to_string(),
            timestamp: self.clock.now(),
            event_type: StreamEventType::ChainStepCompleted {
                chain_id: ctx.chain_id.to_string(),
                step_name: ctx.step_config.name.clone(),
                step_index: ctx.step_idx,
                success: true,
                next_step: None,
            },
            namespace: ctx.namespace.to_string(),
            tenant: ctx.tenant.to_string(),
            action_type: Some(chain_step_action_type(ctx.step_config)),
            action_id: Some(chain_state.origin_action.id.to_string()),
        });
        self.emit_stream_event(StreamEvent {
            id: uuid::Uuid::now_v7().to_string(),
            timestamp: self.clock.now(),
            event_type: StreamEventType::ChainCompleted {
                chain_id: ctx.chain_id.to_string(),
                status: "completed".to_string(),
                execution_path: chain_state.execution_path.clone(),
            },
            namespace: ctx.namespace.to_string(),
            tenant: ctx.tenant.to_string(),
            action_type: Some(chain_state.chain_name.clone()),
            action_id: Some(chain_state.origin_action.id.to_string()),
        });
        info!(chain_id = %ctx.chain_id, "chain completed successfully");
        Ok(())
    }

    async fn handle_step_failed(
        &self,
        ctx: &StepOutcomeContext<'_>,
        chain_state: &mut ChainState,
        current_attempt: u32,
        step_action: Action,
        err: &acteon_core::ActionError,
    ) -> Result<OutcomeDisposition, GatewayError> {
        // Record this attempt in step history.
        if ctx.step_idx < chain_state.step_history.len() {
            chain_state.step_history[ctx.step_idx].push(acteon_core::chain::StepAttempt {
                attempt: current_attempt,
                started_at: ctx.step_started_at,
                completed_at: ctx.now,
                success: false,
                response_body: None,
                error: Some(err.message.clone()),
                duration_ms: ctx.step_duration.as_millis().try_into().unwrap_or(u64::MAX),
            });
        }

        // Check retry policy before applying on_failure.
        if let Some(ref retry_policy) = ctx.step_config.retry
            && current_attempt <= retry_policy.max_retries
            && err.retryable
        {
            self.schedule_step_retry(ctx, chain_state, current_attempt, retry_policy, err)
                .await?;
            return Ok(OutcomeDisposition::RetryScheduled);
        }

        let step_policy = ctx
            .step_config
            .on_failure
            .as_ref()
            .unwrap_or(&acteon_core::chain::StepFailurePolicy::Abort);

        chain_state.step_results[ctx.step_idx] = Some(StepResult {
            step_name: ctx.step_config.name.clone(),
            success: false,
            response_body: None,
            error: Some(err.message.clone()),
            completed_at: ctx.now,
            attempt: Some(current_attempt),
            started_at: Some(ctx.step_started_at),
        });

        match step_policy {
            acteon_core::chain::StepFailurePolicy::Abort => {
                self.handle_step_failed_abort(ctx, chain_state).await?;
            }
            acteon_core::chain::StepFailurePolicy::Skip => {
                self.handle_step_failed_skip(ctx, chain_state).await?;
            }
            acteon_core::chain::StepFailurePolicy::Dlq => {
                self.handle_step_failed_dlq(ctx, chain_state, step_action, err)
                    .await?;
            }
        }
        Ok(OutcomeDisposition::Continue)
    }

    async fn schedule_step_retry(
        &self,
        ctx: &StepOutcomeContext<'_>,
        chain_state: &mut ChainState,
        current_attempt: u32,
        retry_policy: &acteon_core::chain::RetryPolicy,
        err: &acteon_core::ActionError,
    ) -> Result<(), GatewayError> {
        let delay_ms = retry_policy.compute_delay_ms(current_attempt);
        info!(
            chain_id = %ctx.chain_id,
            step = %ctx.step_config.name,
            attempt = current_attempt,
            max_retries = retry_policy.max_retries,
            delay_ms = delay_ms,
            "step failed, scheduling retry"
        );

        // Clear dedup key so the retry can execute.
        let dedup_key = StateKey::new(
            ctx.namespace,
            ctx.tenant,
            KeyKind::Dedup,
            format!(
                "chain-step:{}:{}:a{current_attempt}",
                ctx.chain_id, ctx.step_config.name
            ),
        );
        let _ = self.state.delete(&dedup_key).await;

        // Don't record a final step_result yet — leave it as None for re-execution.
        chain_state.step_results[ctx.step_idx] = None;
        chain_state.updated_at = ctx.now;
        self.persist_chain_state(ctx.chain_key, chain_state, None)
            .await?;

        let ready_at = ctx.now.timestamp_millis() + i64::try_from(delay_ms).unwrap_or(i64::MAX);
        self.state
            .index_chain_ready(ctx.pending_key, ready_at)
            .await?;

        // Emit retry audit event.
        let retry_result = StepResult {
            step_name: ctx.step_config.name.clone(),
            success: false,
            response_body: None,
            error: Some(err.message.clone()),
            completed_at: ctx.now,
            attempt: Some(current_attempt),
            started_at: Some(ctx.step_started_at),
        };
        self.emit_chain_step_audit(
            chain_state,
            ctx.step_config,
            ctx.step_idx,
            "chain_step_retrying",
            &retry_result,
            ctx.step_duration,
            Some(ctx.step_payload),
        )
        .await;
        Ok(())
    }

    async fn handle_step_failed_abort(
        &self,
        ctx: &StepOutcomeContext<'_>,
        chain_state: &mut ChainState,
    ) -> Result<(), GatewayError> {
        chain_state.status = ChainStatus::Failed;
        chain_state.updated_at = ctx.now;
        self.persist_chain_state(ctx.chain_key, chain_state, self.completed_chain_ttl)
            .await?;
        self.cleanup_pending_chain(ctx.namespace, ctx.tenant, ctx.chain_id)
            .await?;
        self.metrics.increment_chains_failed();
        // #5: step failed, Abort
        if let Some(ref sr) = chain_state.step_results[ctx.step_idx] {
            self.emit_chain_step_audit(
                chain_state,
                ctx.step_config,
                ctx.step_idx,
                "chain_step_failed",
                sr,
                ctx.step_duration,
                Some(ctx.step_payload),
            )
            .await;
        }
        self.emit_chain_terminal_audit(chain_state, "chain_failed")
            .await;
        self.emit_stream_event(StreamEvent {
            id: uuid::Uuid::now_v7().to_string(),
            timestamp: self.clock.now(),
            event_type: StreamEventType::ChainStepCompleted {
                chain_id: ctx.chain_id.to_string(),
                step_name: ctx.step_config.name.clone(),
                step_index: ctx.step_idx,
                success: false,
                next_step: None,
            },
            namespace: ctx.namespace.to_string(),
            tenant: ctx.tenant.to_string(),
            action_type: Some(chain_step_action_type(ctx.step_config)),
            action_id: Some(chain_state.origin_action.id.to_string()),
        });
        self.emit_stream_event(StreamEvent {
            id: uuid::Uuid::now_v7().to_string(),
            timestamp: self.clock.now(),
            event_type: StreamEventType::ChainCompleted {
                chain_id: ctx.chain_id.to_string(),
                status: "failed".to_string(),
                execution_path: chain_state.execution_path.clone(),
            },
            namespace: ctx.namespace.to_string(),
            tenant: ctx.tenant.to_string(),
            action_type: Some(chain_state.chain_name.clone()),
            action_id: Some(chain_state.origin_action.id.to_string()),
        });
        warn!(
            chain_id = %ctx.chain_id,
            step = %ctx.step_config.name,
            "chain step failed, aborting"
        );
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    async fn handle_step_failed_skip(
        &self,
        ctx: &StepOutcomeContext<'_>,
        chain_state: &mut ChainState,
    ) -> Result<(), GatewayError> {
        // For skip, also evaluate branch conditions (a failed
        // step may branch to a recovery step).
        let skip_result = chain_state.step_results[ctx.step_idx]
            .as_ref()
            .expect("step result was just set")
            .clone();
        let next_step_idx = Self::resolve_next_step(
            ctx.chain_config,
            ctx.step_idx,
            &skip_result,
            ctx.step_index_map,
        );

        if let Some(next_idx) = next_step_idx {
            chain_state.current_step = next_idx;
            chain_state.updated_at = ctx.now;
            chain_state
                .execution_path
                .push(ctx.chain_config.steps[next_idx].name.clone());
            self.persist_chain_state(ctx.chain_key, chain_state, None)
                .await?;
            let ready_at = ctx.chain_config.steps[next_idx]
                .delay_seconds
                .map_or(0, |d| ctx.now.timestamp_millis() + (d.cast_signed() * 1000));
            self.state
                .index_chain_ready(ctx.pending_key, ready_at)
                .await?;
            // step failed, Skip, more steps
            self.emit_chain_step_audit(
                chain_state,
                ctx.step_config,
                ctx.step_idx,
                "chain_step_skipped",
                &skip_result,
                ctx.step_duration,
                Some(ctx.step_payload),
            )
            .await;
            self.emit_stream_event(StreamEvent {
                id: uuid::Uuid::now_v7().to_string(),
                timestamp: self.clock.now(),
                event_type: StreamEventType::ChainStepCompleted {
                    chain_id: ctx.chain_id.to_string(),
                    step_name: ctx.step_config.name.clone(),
                    step_index: ctx.step_idx,
                    success: false,
                    next_step: Some(ctx.chain_config.steps[next_idx].name.clone()),
                },
                namespace: ctx.namespace.to_string(),
                tenant: ctx.tenant.to_string(),
                action_type: Some(chain_step_action_type(ctx.step_config)),
                action_id: Some(chain_state.origin_action.id.to_string()),
            });
        } else {
            chain_state.status = ChainStatus::Completed;
            chain_state.updated_at = ctx.now;
            self.persist_chain_state(ctx.chain_key, chain_state, self.completed_chain_ttl)
                .await?;
            self.cleanup_pending_chain(ctx.namespace, ctx.tenant, ctx.chain_id)
                .await?;
            self.metrics.increment_chains_completed();
            // step failed, Skip, chain completed
            self.emit_chain_step_audit(
                chain_state,
                ctx.step_config,
                ctx.step_idx,
                "chain_step_skipped",
                &skip_result,
                ctx.step_duration,
                Some(ctx.step_payload),
            )
            .await;
            self.emit_chain_terminal_audit(chain_state, "chain_completed")
                .await;
            self.emit_stream_event(StreamEvent {
                id: uuid::Uuid::now_v7().to_string(),
                timestamp: self.clock.now(),
                event_type: StreamEventType::ChainStepCompleted {
                    chain_id: ctx.chain_id.to_string(),
                    step_name: ctx.step_config.name.clone(),
                    step_index: ctx.step_idx,
                    success: false,
                    next_step: None,
                },
                namespace: ctx.namespace.to_string(),
                tenant: ctx.tenant.to_string(),
                action_type: Some(chain_step_action_type(ctx.step_config)),
                action_id: Some(chain_state.origin_action.id.to_string()),
            });
            self.emit_stream_event(StreamEvent {
                id: uuid::Uuid::now_v7().to_string(),
                timestamp: self.clock.now(),
                event_type: StreamEventType::ChainCompleted {
                    chain_id: ctx.chain_id.to_string(),
                    status: "completed".to_string(),
                    execution_path: chain_state.execution_path.clone(),
                },
                namespace: ctx.namespace.to_string(),
                tenant: ctx.tenant.to_string(),
                action_type: Some(chain_state.chain_name.clone()),
                action_id: Some(chain_state.origin_action.id.to_string()),
            });
        }
        Ok(())
    }

    async fn handle_step_failed_dlq(
        &self,
        ctx: &StepOutcomeContext<'_>,
        chain_state: &mut ChainState,
        step_action: Action,
        err: &acteon_core::ActionError,
    ) -> Result<(), GatewayError> {
        if let Some(ref dlq) = self.dlq
            && dlq
                .push(step_action, err.message.clone(), err.attempts)
                .await
                .is_err()
        {
            tracing::error!("failed action was not retained in dead-letter storage");
        }
        chain_state.status = ChainStatus::Failed;
        chain_state.updated_at = ctx.now;
        self.persist_chain_state(ctx.chain_key, chain_state, self.completed_chain_ttl)
            .await?;
        self.cleanup_pending_chain(ctx.namespace, ctx.tenant, ctx.chain_id)
            .await?;
        self.metrics.increment_chains_failed();
        // #8: step failed, Dlq
        if let Some(ref sr) = chain_state.step_results[ctx.step_idx] {
            self.emit_chain_step_audit(
                chain_state,
                ctx.step_config,
                ctx.step_idx,
                "chain_step_failed",
                sr,
                ctx.step_duration,
                Some(ctx.step_payload),
            )
            .await;
        }
        self.emit_chain_terminal_audit(chain_state, "chain_failed")
            .await;
        if let Some(ref sr) = chain_state.step_results[ctx.step_idx] {
            self.emit_stream_event(StreamEvent {
                id: uuid::Uuid::now_v7().to_string(),
                timestamp: self.clock.now(),
                event_type: StreamEventType::ChainStepCompleted {
                    chain_id: ctx.chain_id.to_string(),
                    step_name: sr.step_name.clone(),
                    step_index: ctx.step_idx,
                    success: false,
                    next_step: None,
                },
                namespace: ctx.namespace.to_string(),
                tenant: ctx.tenant.to_string(),
                action_type: Some(chain_step_action_type(ctx.step_config)),
                action_id: Some(chain_state.origin_action.id.to_string()),
            });
        }
        self.emit_stream_event(StreamEvent {
            id: uuid::Uuid::now_v7().to_string(),
            timestamp: self.clock.now(),
            event_type: StreamEventType::ChainCompleted {
                chain_id: ctx.chain_id.to_string(),
                status: "failed".to_string(),
                execution_path: chain_state.execution_path.clone(),
            },
            namespace: ctx.namespace.to_string(),
            tenant: ctx.tenant.to_string(),
            action_type: Some(chain_state.chain_name.clone()),
            action_id: Some(chain_state.origin_action.id.to_string()),
        });
        Ok(())
    }

    async fn handle_step_unexpected(
        &self,
        ctx: &StepOutcomeContext<'_>,
        chain_state: &mut ChainState,
        outcome: &ActionOutcome,
    ) -> Result<(), GatewayError> {
        // Unexpected outcome — treat as failure.
        chain_state.step_results[ctx.step_idx] = Some(StepResult {
            step_name: ctx.step_config.name.clone(),
            success: false,
            response_body: None,
            error: Some(format!("unexpected outcome: {outcome:?}")),
            completed_at: ctx.now,
            attempt: None,
            started_at: None,
        });
        chain_state.status = ChainStatus::Failed;
        chain_state.updated_at = ctx.now;
        self.persist_chain_state(ctx.chain_key, chain_state, self.completed_chain_ttl)
            .await?;
        self.cleanup_pending_chain(ctx.namespace, ctx.tenant, ctx.chain_id)
            .await?;
        self.metrics.increment_chains_failed();
        // #9: unexpected outcome
        if let Some(ref sr) = chain_state.step_results[ctx.step_idx] {
            self.emit_chain_step_audit(
                chain_state,
                ctx.step_config,
                ctx.step_idx,
                "chain_step_failed",
                sr,
                ctx.step_duration,
                Some(ctx.step_payload),
            )
            .await;
        }
        self.emit_chain_terminal_audit(chain_state, "chain_failed")
            .await;
        self.emit_stream_event(StreamEvent {
            id: uuid::Uuid::now_v7().to_string(),
            timestamp: self.clock.now(),
            event_type: StreamEventType::ChainStepCompleted {
                chain_id: ctx.chain_id.to_string(),
                step_name: ctx.step_config.name.clone(),
                step_index: ctx.step_idx,
                success: false,
                next_step: None,
            },
            namespace: ctx.namespace.to_string(),
            tenant: ctx.tenant.to_string(),
            action_type: Some(chain_step_action_type(ctx.step_config)),
            action_id: Some(chain_state.origin_action.id.to_string()),
        });
        self.emit_stream_event(StreamEvent {
            id: uuid::Uuid::now_v7().to_string(),
            timestamp: self.clock.now(),
            event_type: StreamEventType::ChainCompleted {
                chain_id: ctx.chain_id.to_string(),
                status: "failed".to_string(),
                execution_path: chain_state.execution_path.clone(),
            },
            namespace: ctx.namespace.to_string(),
            tenant: ctx.tenant.to_string(),
            action_type: Some(chain_state.chain_name.clone()),
            action_id: Some(chain_state.origin_action.id.to_string()),
        });
        Ok(())
    }
}
