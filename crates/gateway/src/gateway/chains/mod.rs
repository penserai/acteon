mod advance;
mod advance_outcome;
mod advance_steps;
mod dag;
mod lifecycle;
mod parallel;

use std::collections::HashMap;
use std::time::Duration;

use chrono::Utc;
use tracing::{debug, info, instrument, warn};

use acteon_core::{
    Action, ActionError, ActionOutcome, Caller, ChainConfig, ChainState, ChainStatus,
    ChainStepConfig, ExecutionEventType, ProviderResponse, StepKind, StepResult, StreamEvent,
    StreamEventType, outcome_category, sanitize_outcome,
};
use acteon_executor::ProviderExecutionAdmission;
use acteon_state::{KeyKind, StateKey};

use crate::error::GatewayError;

use super::Gateway;

pub(super) const CHAIN_ANCESTRY_LABEL: &str = "acteon.chain.ancestry";
pub(super) const CHAIN_PARENT_ID_LABEL: &str = "acteon.chain.parent_id";
pub(super) const CHAIN_PARENT_STEP_LABEL: &str = "acteon.chain.parent_step";
pub(super) const CHAIN_ROOT_ACTION_LABEL: &str = "acteon.chain.root_action_id";
const MAX_CHAIN_DISPATCH_DEPTH: usize = 8;

fn chain_ancestry(action: &Action) -> Vec<String> {
    action
        .metadata
        .labels
        .get(CHAIN_ANCESTRY_LABEL)
        .and_then(|value| serde_json::from_str::<Vec<String>>(value).ok())
        .unwrap_or_default()
}

fn chain_dispatch_failure(code: &str, message: String, retryable: bool) -> ActionOutcome {
    ActionOutcome::Failed(ActionError {
        code: code.to_owned(),
        message,
        retryable,
        attempts: 1,
    })
}

fn gateway_error_is_retryable(error: &GatewayError) -> bool {
    matches!(
        error,
        GatewayError::State(_)
            | GatewayError::Rule(_)
            | GatewayError::Provider(_)
            | GatewayError::LockFailed(_)
            | GatewayError::AuditWriteFailed(_)
    )
}

fn normalize_chain_dispatch_outcome(action_id: &str, outcome: ActionOutcome) -> ActionOutcome {
    match outcome {
        ActionOutcome::Failed(error) => ActionOutcome::Failed(error),
        ActionOutcome::CircuitOpen { provider, .. } => chain_dispatch_failure(
            "circuit_open",
            format!("dispatch circuit is open for provider {provider}"),
            true,
        ),
        ActionOutcome::Throttled { retry_after } => chain_dispatch_failure(
            "throttled",
            format!("dispatch throttled for {} ms", retry_after.as_millis()),
            true,
        ),
        ActionOutcome::QuotaExceeded { .. } => chain_dispatch_failure(
            "quota_exceeded",
            "dispatch blocked by quota policy".to_owned(),
            false,
        ),
        ActionOutcome::Executed(response) => {
            ActionOutcome::Executed(ProviderResponse::success(serde_json::json!({
                "outcome": "executed",
                "action_id": action_id,
                "body": response.body,
            })))
        }
        ActionOutcome::Rerouted {
            original_provider,
            new_provider,
            response,
        } => ActionOutcome::Executed(ProviderResponse::success(serde_json::json!({
            "outcome": "rerouted",
            "action_id": action_id,
            "original_provider": original_provider,
            "provider": new_provider,
            "body": response.body,
        }))),
        other => {
            let category = outcome_category(&other);
            ActionOutcome::Executed(ProviderResponse::success(serde_json::json!({
                "outcome": category,
                "action_id": action_id,
                "details": sanitize_outcome(&other),
            })))
        }
    }
}

fn chain_step_action_type(step: &ChainStepConfig) -> String {
    match step.kind() {
        StepKind::Dispatch(dispatch) => dispatch.action_type.clone(),
        _ => step.action_type.clone(),
    }
}

impl Gateway {
    /// Handle the chain verdict: create chain state and start async execution.
    #[instrument(name = "gateway.handle_chain", skip(self, action, execution_admission), fields(%chain_name))]
    pub(crate) async fn handle_chain(
        &self,
        action: &Action,
        chain_name: &str,
        caller: Option<&Caller>,
        admitted: Option<&crate::admission::AdmittedChain>,
        execution_admission: Option<&dyn ProviderExecutionAdmission>,
    ) -> Result<ActionOutcome, GatewayError> {
        let governed = self.provider_execution.requires_authority();
        let (origin_action, parent_chain_id, parent_step_index) =
            Self::prepare_chain_origin(action, chain_name, governed)?;

        let chain_config = match admitted {
            Some(plan) => plan.config.clone(),
            None => self.chain_domain.get(chain_name).ok_or_else(|| {
                GatewayError::ChainError(format!("chain configuration not found: {chain_name}"))
            })?,
        };
        if chain_config.steps.is_empty() {
            return Err(GatewayError::ChainError(format!(
                "chain '{chain_name}' has no steps"
            )));
        }

        let chain_id = Self::resolve_chain_id(action, chain_name, admitted, governed);
        if governed {
            self.admit_and_verify_governed_chain(
                action,
                chain_name,
                &chain_id,
                &chain_config,
                execution_admission,
            )
            .await?;
        }

        let now = self.clock.now();
        let total_steps = chain_config.steps.len();
        let first_step = chain_config.steps[0].name.clone();
        #[allow(clippy::cast_possible_wrap)]
        let expires_at = chain_config
            .timeout_seconds
            .map(|secs| now + chrono::Duration::seconds(secs as i64));

        if chain_config.has_branches() {
            let validation_errors = chain_config.validate();
            if !validation_errors.is_empty() {
                return Err(GatewayError::ChainError(format!(
                    "invalid chain configuration '{}': {}",
                    chain_name,
                    validation_errors.join("; ")
                )));
            }
        }

        let mut chain_state = Self::build_initial_chain_state(
            action,
            origin_action,
            chain_name,
            &chain_id,
            &chain_config,
            &first_step,
            now,
            expires_at,
            parent_chain_id,
            parent_step_index,
            caller,
            admitted,
        );

        // Pin the definition before any state is persisted: an execution
        // must never exist without its version being resolvable.
        self.pin_chain_for_start(action, &chain_config, admitted.is_some())
            .await?;

        let chain_key = StateKey::new(
            action.namespace.as_str(),
            action.tenant.as_str(),
            KeyKind::Chain,
            &chain_id,
        );
        if let Err(error) = self
            .persist_chain_state(&chain_key, &mut chain_state, None)
            .await
        {
            if admitted.is_none() && !governed {
                return Err(error);
            }
            return self
                .recover_existing_admitted_chain(
                    action,
                    chain_name,
                    chain_id,
                    &chain_config,
                    admitted,
                    total_steps,
                    first_step,
                    error,
                )
                .await;
        }

        self.finalize_new_chain_start(action, &chain_state, &chain_config, admitted, now)
            .await?;

        Ok(ActionOutcome::ChainStarted {
            chain_id,
            chain_name: chain_name.to_owned(),
            total_steps,
            first_step,
        })
    }

    fn prepare_chain_origin(
        action: &Action,
        chain_name: &str,
        governed: bool,
    ) -> Result<(Action, Option<String>, Option<usize>), GatewayError> {
        let mut ancestry = if governed {
            Vec::new()
        } else {
            chain_ancestry(action)
        };
        if ancestry.iter().any(|ancestor| ancestor == chain_name) {
            return Err(GatewayError::ChainError(format!(
                "chain dispatch cycle detected: {} -> {chain_name}",
                ancestry.join(" -> ")
            )));
        }
        if ancestry.len() >= MAX_CHAIN_DISPATCH_DEPTH {
            return Err(GatewayError::ChainError(format!(
                "chain dispatch depth exceeds maximum of {MAX_CHAIN_DISPATCH_DEPTH}"
            )));
        }
        ancestry.push(chain_name.to_owned());

        let parent_chain_id = if governed {
            None
        } else {
            action.metadata.labels.get(CHAIN_PARENT_ID_LABEL).cloned()
        };
        let parent_step_index = (!governed)
            .then(|| {
                action
                    .metadata
                    .labels
                    .get(CHAIN_PARENT_STEP_LABEL)
                    .and_then(|value| value.parse::<usize>().ok())
            })
            .flatten();
        let mut origin_action = action.clone();
        if !governed {
            origin_action.metadata.labels.insert(
                CHAIN_ANCESTRY_LABEL.to_owned(),
                serde_json::to_string(&ancestry).expect("a string vector always serializes"),
            );
            origin_action
                .metadata
                .labels
                .entry(CHAIN_ROOT_ACTION_LABEL.to_owned())
                .or_insert_with(|| action.id.to_string());
        }
        Ok((origin_action, parent_chain_id, parent_step_index))
    }

    fn resolve_chain_id(
        action: &Action,
        chain_name: &str,
        admitted: Option<&crate::admission::AdmittedChain>,
        governed: bool,
    ) -> String {
        admitted.map_or_else(
            || {
                if governed {
                    let identity = serde_json::to_vec(&(
                        action.namespace.as_str(),
                        action.tenant.as_str(),
                        action.id.to_string(),
                        chain_name,
                    ))
                    .expect("string tuple serializes");
                    uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL, &identity).to_string()
                } else {
                    uuid::Uuid::new_v4().to_string()
                }
            },
            |plan| plan.chain_id.clone(),
        )
    }

    async fn admit_and_verify_governed_chain(
        &self,
        action: &Action,
        chain_name: &str,
        chain_id: &str,
        chain_config: &ChainConfig,
        execution_admission: Option<&dyn ProviderExecutionAdmission>,
    ) -> Result<(), GatewayError> {
        let boundary = self.chain_execution.as_ref().ok_or_else(|| {
            GatewayError::ChainError(
                "configured host has no durable chain execution boundary".into(),
            )
        })?;
        let job_id = uuid::Uuid::parse_str(chain_id)
            .map_err(|_| GatewayError::ChainError("invalid admitted chain identity".into()))?;
        if let Some(admission) = execution_admission {
            let mut definitions = self.chain_domain.definitions();
            definitions.insert(chain_name.to_owned(), chain_config.clone());
            admission
                .admit_chain(job_id, action, chain_name, &definitions)
                .await
                .map_err(|_| {
                    GatewayError::ChainError("complete chain plan admission refused".into())
                })?;
        }
        let job = boundary
            .recover_job(action.namespace.as_str(), action.tenant.as_str(), job_id)
            .await
            .map_err(|_| {
                GatewayError::ChainError("chain lacks admitted durable provenance".into())
            })?;
        if job.root_definition().name != chain_name
            || acteon_executor::governed::governed_provider_input_digest(job.origin()).ok()
                != acteon_executor::governed::governed_provider_input_digest(action).ok()
        {
            return Err(GatewayError::ChainError(
                "chain work differs from admitted provenance".into(),
            ));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn build_initial_chain_state(
        action: &Action,
        origin_action: Action,
        chain_name: &str,
        chain_id: &str,
        chain_config: &ChainConfig,
        first_step: &str,
        now: chrono::DateTime<Utc>,
        expires_at: Option<chrono::DateTime<Utc>>,
        parent_chain_id: Option<String>,
        parent_step_index: Option<usize>,
        caller: Option<&Caller>,
        admitted: Option<&crate::admission::AdmittedChain>,
    ) -> ChainState {
        let total_steps = chain_config.steps.len();
        ChainState {
            state_version: None,
            history_retention: None,
            chain_id: chain_id.to_owned(),
            chain_name: chain_name.to_owned(),
            origin_action,
            current_step: 0,
            total_steps,
            status: ChainStatus::Running,
            terminal_outcome: None,
            step_results: vec![None; total_steps],
            started_at: now,
            updated_at: now,
            expires_at,
            namespace: action.namespace.to_string(),
            tenant: action.tenant.to_string(),
            cancel_reason: None,
            cancelled_by: None,
            cancellation_handoff: None,
            execution_path: vec![first_step.to_owned()],
            parent_chain_id,
            parent_step_index,
            child_chain_ids: Vec::new(),
            task_id: None,
            parallel_state: None,
            parallel_sub_results: HashMap::new(),
            step_attempts: vec![0; total_steps],
            step_history: vec![Vec::new(); total_steps],
            caller: caller.cloned(),
            chain_version: chain_config.version,
            config_snapshot: None,
            dispatch_receipt_id: admitted.map(|plan| plan.receipt_id.clone()),
            search_attributes: action
                .metadata
                .labels
                .iter()
                .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
                .collect(),
            wait_state: None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn recover_existing_admitted_chain(
        &self,
        action: &Action,
        chain_name: &str,
        chain_id: String,
        chain_config: &ChainConfig,
        admitted: Option<&crate::admission::AdmittedChain>,
        total_steps: usize,
        first_step: String,
        error: GatewayError,
    ) -> Result<ActionOutcome, GatewayError> {
        let existing = self
            .get_chain_status(action.namespace.as_str(), action.tenant.as_str(), &chain_id)
            .await?
            .ok_or(error)?;
        if existing.chain_name != chain_name
            || existing.origin_action.id != action.id
            || existing.chain_version != chain_config.version
        {
            return Err(GatewayError::ChainError(
                "admitted chain identity mismatch".into(),
            ));
        }
        if existing.dispatch_receipt_id.as_deref() != admitted.map(|plan| plan.receipt_id.as_str())
        {
            return Err(GatewayError::ChainError(
                "admitted chain receipt mismatch".into(),
            ));
        }
        self.append_admitted_chain_start_history(&existing).await?;
        if existing.status.is_active() {
            self.repair_chain_discovery(&existing).await?;
        }
        Ok(ActionOutcome::ChainStarted {
            chain_id,
            chain_name: chain_name.to_owned(),
            total_steps,
            first_step,
        })
    }

    async fn finalize_new_chain_start(
        &self,
        action: &Action,
        chain_state: &ChainState,
        chain_config: &ChainConfig,
        admitted: Option<&crate::admission::AdmittedChain>,
        now: chrono::DateTime<Utc>,
    ) -> Result<(), GatewayError> {
        self.initialize_execution_history(
            action.namespace.as_str(),
            action.tenant.as_str(),
            &chain_state.chain_id,
        )
        .await?;
        if admitted.is_some() {
            self.append_admitted_chain_start_history(chain_state)
                .await?;
        } else {
            self.append_execution_history(
                action.namespace.as_str(),
                action.tenant.as_str(),
                &chain_state.chain_id,
                ExecutionEventType::ExecutionStarted {
                    name: chain_state.chain_name.clone(),
                    version: chain_config.version,
                    input: action.payload.clone(),
                },
                None,
            )
            .await;
        }

        let pending_key = StateKey::new(
            action.namespace.as_str(),
            action.tenant.as_str(),
            KeyKind::PendingChains,
            &chain_state.chain_id,
        );
        let pending_val = serde_json::json!({
            "chain_id": &chain_state.chain_id,
            "chain_name": &chain_state.chain_name,
            "started_at": now.to_rfc3339(),
        });
        self.state
            .set(&pending_key, &pending_val.to_string(), None)
            .await?;
        let ready_at = chain_config.steps[0]
            .delay_seconds
            .map_or(0, |d| now.timestamp_millis() + (d.cast_signed() * 1000));
        self.state.index_chain_ready(&pending_key, ready_at).await?;

        self.metrics.increment_chains_started();
        info!(
            chain_id = %chain_state.chain_id,
            chain_name = %chain_state.chain_name,
            total_steps = chain_state.total_steps,
            "chain execution started"
        );
        Ok(())
    }

    async fn pin_chain_for_start(
        &self,
        action: &Action,
        chain_config: &ChainConfig,
        admitted: bool,
    ) -> Result<(), GatewayError> {
        if admitted {
            self.pin_admitted_chain_definition(action, chain_config)
                .await
        } else {
            self.pin_chain_definition(
                action.namespace.as_str(),
                action.tenant.as_str(),
                chain_config,
            )
            .await
        }
    }

    /// Earliest wake deadline for a parked chain: the step's own deadline
    /// (timer fire, signal/worker timeout) or the chain-level `expires_at`,
    /// whichever comes first. Chains parked on an untimed wait still wake
    /// at `expires_at` so the chain-level timeout is enforced.
    pub(crate) fn park_wake_at_ms(
        step_deadline: Option<chrono::DateTime<Utc>>,
        expires_at: Option<chrono::DateTime<Utc>>,
    ) -> Option<i64> {
        match (step_deadline, expires_at) {
            (Some(a), Some(b)) => Some(a.min(b).timestamp_millis()),
            (Some(a), None) => Some(a.timestamp_millis()),
            (None, Some(b)) => Some(b.timestamp_millis()),
            (None, None) => None,
        }
    }

    /// Determine the next step index after a step completes, considering branch
    /// conditions on the completed step.
    ///
    /// Returns `Some(index)` for the next step to execute, or `None` if the
    /// chain should complete (no more steps).
    pub(super) fn resolve_next_step(
        chain_config: &ChainConfig,
        step_idx: usize,
        step_result: &StepResult,
        step_index_map: &HashMap<String, usize>,
    ) -> Option<usize> {
        // Defensive: `step_idx` comes from persisted chain state and the
        // definition may have shrunk under it (see `advance_chain`). Treat an
        // out-of-bounds index as "no next step" rather than panicking.
        let step_config = chain_config.steps.get(step_idx)?;

        // If the step has branches, evaluate them.
        if step_config.has_branches() {
            // Evaluate branch conditions in order; first match wins.
            for branch in &step_config.branches {
                if branch.evaluate(step_result) {
                    return step_index_map.get(&branch.target).copied();
                }
            }

            // No branch matched — use default_next if set.
            if let Some(ref default_next) = step_config.default_next {
                return step_index_map.get(default_next).copied();
            }

            // Branches were defined but none matched and no default_next —
            // fall through to sequential advancement.
            debug!(
                step = step_config.name,
                "branch conditions defined but none matched and no default_next; \
                 falling through to sequential advancement"
            );
        }

        // Fall through to sequential advancement.
        let next = step_idx + 1;
        if next < chain_config.steps.len() {
            Some(next)
        } else {
            None
        }
    }

    /// Record a resolved wait step (timer fired, signal received, worker
    /// task completed) and advance the chain to the next step or complete
    /// it. Mirrors the provider-step success path. Caller holds the chain
    /// lock and releases it afterwards.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn complete_wait_step(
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
        step_result: StepResult,
        step_index_map: &HashMap<String, usize>,
        audit_outcome: &str,
    ) -> Result<(), GatewayError> {
        let now = self.clock.now();
        chain_state.step_results[step_idx] = Some(step_result.clone());

        let next_step_idx =
            Self::resolve_next_step(chain_config, step_idx, &step_result, step_index_map);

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
            self.emit_chain_step_audit(
                chain_state,
                step_config,
                step_idx,
                audit_outcome,
                &step_result,
                Duration::ZERO,
                None,
            )
            .await;
            self.emit_stream_event(StreamEvent {
                id: uuid::Uuid::now_v7().to_string(),
                timestamp: self.clock.now(),
                event_type: StreamEventType::ChainStepCompleted {
                    chain_id: chain_id.to_string(),
                    step_name: step_config.name.clone(),
                    step_index: step_idx,
                    success: step_result.success,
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
            self.emit_chain_step_audit(
                chain_state,
                step_config,
                step_idx,
                audit_outcome,
                &step_result,
                Duration::ZERO,
                None,
            )
            .await;
            self.emit_chain_terminal_audit(chain_state, "chain_completed")
                .await;
            self.emit_stream_event(StreamEvent {
                id: uuid::Uuid::now_v7().to_string(),
                timestamp: self.clock.now(),
                event_type: StreamEventType::ChainStepCompleted {
                    chain_id: chain_id.to_string(),
                    step_name: step_config.name.clone(),
                    step_index: step_idx,
                    success: step_result.success,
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
        Ok(())
    }

    /// Record a failed wait/worker step and apply the step's failure policy
    /// (`skip` advances; `abort` / `dlq` fail the chain). Caller holds the
    /// chain lock and releases it afterwards.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn fail_wait_step(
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
        step_result: StepResult,
        step_index_map: &HashMap<String, usize>,
    ) -> Result<(), GatewayError> {
        let now = self.clock.now();
        let step_policy = step_config
            .on_failure
            .as_ref()
            .unwrap_or(&acteon_core::chain::StepFailurePolicy::Abort);

        if *step_policy == acteon_core::chain::StepFailurePolicy::Skip {
            return self
                .complete_wait_step(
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
                    "chain_step_skipped",
                )
                .await;
        }

        // Abort / Dlq: fail the chain. (Wait steps have no dispatchable
        // action to push to the DLQ, so Dlq degrades to Abort here.)
        chain_state.step_results[step_idx] = Some(step_result.clone());
        chain_state.status = ChainStatus::Failed;
        chain_state.updated_at = now;
        self.persist_chain_state(chain_key, chain_state, self.completed_chain_ttl)
            .await?;
        self.cleanup_pending_chain(namespace, tenant, chain_id)
            .await?;
        self.metrics.increment_chains_failed();
        self.emit_chain_step_audit(
            chain_state,
            step_config,
            step_idx,
            "chain_step_failed",
            &step_result,
            Duration::ZERO,
            None,
        )
        .await;
        self.emit_chain_terminal_audit(chain_state, "chain_failed")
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
            "wait step failed, aborting chain"
        );
        Ok(())
    }

    /// Find an existing child chain for a sub-chain step.
    ///
    /// Consults the parent's cached child IDs, then the authoritative child
    /// rows. A child row is written before its parent can persist the reverse
    /// link, so the fallback prevents an interrupted admission from starting a
    /// second child on retry.
    async fn find_child_chain_for_step(
        &self,
        parent: &ChainState,
        sub_chain_name: &str,
        step_idx: usize,
    ) -> Result<Option<ChainState>, GatewayError> {
        let admission = StateKey::new(
            parent.namespace.as_str(),
            parent.tenant.as_str(),
            KeyKind::Custom(crate::execution::CHAIN_CHILD_ADMISSION_KIND.into()),
            format!("{}:{step_idx}", parent.chain_id),
        );
        if let Some(child_id) = self.state.get(&admission).await?
            && let Some(child) = self
                .get_chain_status(&parent.namespace, &parent.tenant, &child_id)
                .await?
            && child.parent_chain_id.as_deref() == Some(parent.chain_id.as_str())
            && child.parent_step_index == Some(step_idx)
            && child.chain_name == sub_chain_name
        {
            return Ok(Some(child));
        }
        for child_id in &parent.child_chain_ids {
            let child_key = StateKey::new(
                parent.namespace.as_str(),
                parent.tenant.as_str(),
                KeyKind::Chain,
                child_id,
            );
            if let Some(raw) = self.state.get(&child_key).await? {
                let json = self.decrypt_state_value(&raw)?;
                if let Ok(child_state) = serde_json::from_str::<ChainState>(&json)
                    && child_state.chain_name == sub_chain_name
                    && child_state.parent_step_index == Some(step_idx)
                {
                    return Ok(Some(child_state));
                }
            }
        }

        // A recoverable reverse projection avoids scanning the tenant's entire
        // execution population after an interrupted parent-link write.
        for child_id in self
            .indexed_child_chain_ids(
                parent.namespace.as_str(),
                parent.tenant.as_str(),
                parent.chain_id.as_str(),
            )
            .await?
        {
            let Some(child_state) = self
                .get_chain_status(&parent.namespace, &parent.tenant, &child_id)
                .await?
            else {
                continue;
            };
            if child_state.parent_chain_id.as_deref() == Some(parent.chain_id.as_str())
                && child_state.parent_step_index == Some(step_idx)
                && child_state.chain_name == sub_chain_name
            {
                return Ok(Some(child_state));
            }
        }
        Ok(None)
    }

    /// Return child execution IDs from the recoverable reverse projection.
    /// Every result is revalidated from canonical state by cancellation.
    async fn find_child_chain_ids(&self, parent: &ChainState) -> Result<Vec<String>, GatewayError> {
        let mut child_ids = Vec::new();
        for child_id in self
            .indexed_child_chain_ids(
                parent.namespace.as_str(),
                parent.tenant.as_str(),
                parent.chain_id.as_str(),
            )
            .await?
        {
            let Some(child_state) = self
                .get_chain_status(&parent.namespace, &parent.tenant, &child_id)
                .await?
            else {
                continue;
            };
            if child_state.namespace == parent.namespace
                && child_state.tenant == parent.tenant
                && child_state.chain_id == child_id
                && child_state.parent_chain_id.as_deref() == Some(parent.chain_id.as_str())
            {
                child_ids.push(child_state.chain_id);
            }
        }
        Ok(child_ids)
    }

    /// Construct the initial [`ChainState`] for a newly admitted sub-chain.
    fn build_sub_chain_state(
        parent: &ChainState,
        step_idx: usize,
        child_id: &str,
        sub_chain_name: &str,
        sub_config: &ChainConfig,
        now: chrono::DateTime<chrono::Utc>,
    ) -> ChainState {
        let total_steps = sub_config.steps.len();
        let first_step = sub_config.steps[0].name.clone();

        // Child timeout: min(parent remaining, sub-chain own timeout).
        #[allow(clippy::cast_possible_wrap)]
        let child_timeout = sub_config
            .timeout_seconds
            .map(|secs| now + chrono::Duration::seconds(secs as i64));
        let expires_at = match (parent.expires_at, child_timeout) {
            (Some(p), Some(c)) => Some(p.min(c)),
            (Some(p), None) => Some(p),
            (None, Some(c)) => Some(c),
            (None, None) => None,
        };

        ChainState {
            state_version: None,
            history_retention: None,
            chain_id: child_id.to_owned(),
            chain_name: sub_chain_name.to_owned(),
            origin_action: parent.origin_action.clone(),
            current_step: 0,
            total_steps,
            status: ChainStatus::Running,
            terminal_outcome: None,
            step_results: vec![None; total_steps],
            started_at: now,
            updated_at: now,
            expires_at,
            namespace: parent.namespace.clone(),
            tenant: parent.tenant.clone(),
            cancel_reason: None,
            cancelled_by: None,
            cancellation_handoff: None,
            execution_path: vec![first_step],
            parent_chain_id: Some(parent.chain_id.clone()),
            parent_step_index: Some(step_idx),
            child_chain_ids: Vec::new(),
            task_id: None,
            parallel_state: None,
            parallel_sub_results: HashMap::new(),
            step_attempts: vec![0; total_steps],
            step_history: vec![Vec::new(); total_steps],
            // Sub-chains inherit the originating caller for audit attribution.
            caller: parent.caller.clone(),
            chain_version: sub_config.version,
            config_snapshot: None,
            dispatch_receipt_id: None,
            search_attributes: parent.search_attributes.clone(),
            wait_state: None,
        }
    }

    /// Write the pending-chain entry and schedule the child chain's initial
    /// readiness timestamp.
    async fn index_pending_sub_chain(
        &self,
        parent: &ChainState,
        child_id: &str,
        sub_chain_name: &str,
        sub_config: &ChainConfig,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), GatewayError> {
        let child_pending_key = StateKey::new(
            parent.namespace.as_str(),
            parent.tenant.as_str(),
            KeyKind::PendingChains,
            child_id,
        );
        let pending_val = serde_json::json!({
            "chain_id": child_id,
            "chain_name": sub_chain_name,
            "started_at": now.to_rfc3339(),
            "parent_chain_id": parent.chain_id,
        });
        self.state
            .set(&child_pending_key, &pending_val.to_string(), None)
            .await?;
        let ready_at = sub_config.steps[0]
            .delay_seconds
            .map_or(0, |d| now.timestamp_millis() + (d.cast_signed() * 1000));
        self.state
            .index_chain_ready(&child_pending_key, ready_at)
            .await?;
        Ok(())
    }

    /// Start a sub-chain as a child of the given parent chain.
    ///
    /// Creates a new `ChainState` for the child, links it to the parent, and
    /// persists both. Returns the child chain ID.
    async fn start_sub_chain(
        &self,
        parent: &mut ChainState,
        step_idx: usize,
        sub_chain_name: &str,
    ) -> Result<String, GatewayError> {
        let sub_config = self.chain_domain.get(sub_chain_name).ok_or_else(|| {
            GatewayError::ChainError(format!(
                "sub-chain configuration not found: {sub_chain_name}"
            ))
        })?;

        if sub_config.steps.is_empty() {
            return Err(GatewayError::ChainError(format!(
                "sub-chain '{sub_chain_name}' has no steps"
            )));
        }

        let admission = StateKey::new(
            parent.namespace.as_str(),
            parent.tenant.as_str(),
            KeyKind::Custom(crate::execution::CHAIN_CHILD_ADMISSION_KIND.into()),
            format!("{}:{step_idx}", parent.chain_id),
        );
        let proposed_child_id = uuid::Uuid::new_v4().to_string();
        let child_id = if self
            .state
            .check_and_set(&admission, &proposed_child_id, None)
            .await?
        {
            proposed_child_id
        } else {
            self.state.get(&admission).await?.ok_or_else(|| {
                GatewayError::ChainError(
                    "child admission receipt disappeared during recovery".into(),
                )
            })?
        };
        if let Some(existing) = self
            .get_chain_status(&parent.namespace, &parent.tenant, &child_id)
            .await?
        {
            if !parent.child_chain_ids.contains(&child_id) {
                parent.child_chain_ids.push(child_id.clone());
            }
            return Ok(existing.chain_id);
        }

        let now = self.clock.now();
        let mut child_state = Self::build_sub_chain_state(
            parent,
            step_idx,
            &child_id,
            sub_chain_name,
            &sub_config,
            now,
        );

        self.pin_chain_definition(&parent.namespace, &parent.tenant, &sub_config)
            .await?;

        self.append_execution_history(
            &parent.namespace,
            &parent.tenant,
            &child_id,
            ExecutionEventType::ExecutionStarted {
                name: sub_chain_name.to_owned(),
                version: sub_config.version,
                input: parent.origin_action.payload.clone(),
            },
            None,
        )
        .await;
        self.append_execution_history(
            &parent.namespace,
            &parent.tenant,
            &parent.chain_id,
            ExecutionEventType::ChildStarted {
                child_id: child_id.clone(),
                name: sub_chain_name.to_owned(),
            },
            None,
        )
        .await;

        let child_key = StateKey::new(
            parent.namespace.as_str(),
            parent.tenant.as_str(),
            KeyKind::Chain,
            &child_id,
        );
        self.persist_chain_state(&child_key, &mut child_state, None)
            .await?;
        self.index_pending_sub_chain(parent, &child_id, sub_chain_name, &sub_config, now)
            .await?;

        parent.child_chain_ids.push(child_id.clone());
        self.metrics.increment_chains_started();

        info!(
            parent_chain_id = %parent.chain_id,
            child_chain_id = %child_id,
            sub_chain = %sub_chain_name,
            total_steps = child_state.total_steps,
            "sub-chain execution started"
        );

        Ok(child_id)
    }

    /// Extract the result from a completed sub-chain to use as the parent
    /// step's result.
    fn extract_sub_chain_result(&self, sub_chain_name: &str, child: &ChainState) -> StepResult {
        // Find the last completed step in the child's execution path.
        let last_result = child
            .execution_path
            .iter()
            .rev()
            .find_map(|step_name| {
                child
                    .step_results
                    .iter()
                    .flatten()
                    .find(|r| r.step_name == *step_name)
            })
            .or_else(|| child.step_results.iter().flatten().last());

        match last_result {
            Some(child_result) => StepResult {
                step_name: format!("sub_chain:{sub_chain_name}"),
                success: child_result.success,
                response_body: child_result.response_body.clone(),
                error: child_result.error.clone(),
                completed_at: child_result.completed_at,
                attempt: None,
                started_at: None,
            },
            None => StepResult {
                step_name: format!("sub_chain:{sub_chain_name}"),
                success: true,
                response_body: None,
                error: None,
                completed_at: self.clock.now(),
                attempt: None,
                started_at: None,
            },
        }
    }
}
