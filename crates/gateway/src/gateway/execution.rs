use std::sync::Arc;
use std::time::Duration;

use tracing::{debug, instrument};

use acteon_core::{Action, ActionOutcome, ChainState};
use acteon_executor::{ProviderExecutionAdmission, ProviderInvocation, ProviderInvocationOrigin};

use crate::circuit_breaker::CircuitBreakerRegistry;
use crate::error::GatewayError;

use super::{Gateway, ProviderDispatchCondition};

impl Gateway {
    /// Walk the fallback chain for an open circuit, returning either the name
    /// of a healthy fallback provider or the list of fallbacks that were tried.
    async fn resolve_fallback_chain<'a>(
        &self,
        registry: &'a CircuitBreakerRegistry,
        start: &'a str,
    ) -> Result<&'a str, Vec<String>> {
        let mut fallback_chain = Vec::new();
        let mut visited = std::collections::HashSet::new();
        visited.insert(start);
        let mut current_name: &str = start;

        loop {
            let next_fallback = registry
                .get(current_name)
                .and_then(|cb| cb.config().fallback_provider.as_deref());

            let Some(fallback_name) = next_fallback else {
                break;
            };

            // Cycle detection (defense-in-depth; builder also validates).
            if !visited.insert(fallback_name) {
                break;
            }

            fallback_chain.push(fallback_name.to_string());

            if self.providers.get(fallback_name).is_none() {
                break;
            }

            // Check the fallback's circuit breaker.
            if let Some(fallback_cb) = registry.get(fallback_name) {
                let (fb_state, fb_transition) = fallback_cb.try_acquire_permit().await;
                if let Some((_from, _to)) = fb_transition {
                    self.metrics.increment_circuit_transitions();
                }
                if fb_state == crate::circuit_breaker::CircuitState::Open {
                    current_name = fallback_name;
                    continue;
                }
            }

            // Fallback is available (no CB or CB is closed/half-open).
            return Ok(fallback_name);
        }

        Err(fallback_chain)
    }

    /// Execute an action on a fallback provider and record the result.
    async fn execute_on_fallback(
        &self,
        action: &Action,
        registry: &CircuitBreakerRegistry,
        target_name: &str,
        execution_admission: Option<&dyn ProviderExecutionAdmission>,
        condition: Option<&ProviderDispatchCondition>,
    ) -> ActionOutcome {
        let target = self
            .providers
            .get(target_name)
            .expect("fallback provider existence checked in resolve_fallback_chain");

        debug!(
            provider = %action.provider,
            fallback = %target_name,
            "circuit open, rerouting to fallback provider"
        );
        let exec_start = self.clock.monotonic();
        let result = self
            .invoke_provider(
                action,
                &target,
                None,
                ProviderInvocationOrigin::Fallback,
                execution_admission,
                condition,
            )
            .await;
        let latency_us = u64::try_from(
            self.clock
                .monotonic()
                .saturating_sub(exec_start)
                .as_micros(),
        )
        .unwrap_or(u64::MAX);

        // Record per-provider metrics for the fallback provider.
        match &result {
            ActionOutcome::Executed(_) => {
                self.provider_metrics
                    .record_success(target_name, latency_us);
            }
            ActionOutcome::Failed(err) => {
                self.provider_metrics
                    .record_failure(target_name, latency_us, &err.message);
            }
            _ => {}
        }

        // Record result in the fallback provider's circuit breaker.
        if let Some(fallback_cb) = registry.get(target_name) {
            let fb_transition = match &result {
                ActionOutcome::Executed(_) => fallback_cb.record_success().await,
                ActionOutcome::Failed(err) if err.retryable => fallback_cb.record_failure().await,
                _ => None,
            };
            if fb_transition.is_some() {
                self.metrics.increment_circuit_transitions();
            }
        }

        self.metrics.increment_circuit_fallbacks();
        match result {
            ActionOutcome::Executed(ref resp) => ActionOutcome::Rerouted {
                original_provider: action.provider.to_string(),
                new_provider: target_name.to_string(),
                response: resp.clone(),
            },
            other => other,
        }
    }

    /// Look up the action's provider and execute through the executor.
    ///
    /// When a circuit breaker is configured for the provider and the circuit
    /// is open, the request is rejected immediately. If a fallback provider is
    /// configured, the gateway walks the fallback chain recursively until it
    /// finds a healthy provider or exhausts the chain.
    #[instrument(name = "gateway.execute_action", skip(self, action, execution_admission), fields(provider = %action.provider))]
    pub(super) async fn execute_action(
        &self,
        action: &Action,
        execution_admission: Option<&dyn ProviderExecutionAdmission>,
    ) -> ActionOutcome {
        self.execute_action_condition(action, execution_admission, None)
            .await
    }

    pub(super) async fn execute_action_condition(
        &self,
        action: &Action,
        execution_admission: Option<&dyn ProviderExecutionAdmission>,
        condition: Option<&ProviderDispatchCondition>,
    ) -> ActionOutcome {
        // Check circuit breaker before executing — walk the fallback chain.
        if let Some(ref registry) = self.circuit_breakers
            && let Some(cb) = registry.get(action.provider.as_str())
        {
            let (state, transition) = cb.try_acquire_permit().await;
            if let Some((_from, _to)) = transition {
                self.metrics.increment_circuit_transitions();
            }
            if state == crate::circuit_breaker::CircuitState::Open {
                match self
                    .resolve_fallback_chain(registry, action.provider.as_str())
                    .await
                {
                    Ok(target_name) => {
                        return self
                            .execute_on_fallback(
                                action,
                                registry,
                                target_name,
                                execution_admission,
                                condition,
                            )
                            .await;
                    }
                    Err(fallback_chain) => {
                        self.metrics.increment_circuit_open();
                        return ActionOutcome::CircuitOpen {
                            provider: action.provider.to_string(),
                            fallback_chain,
                        };
                    }
                }
            }
        }

        let Some(provider) = self.providers.get(action.provider.as_str()) else {
            self.metrics.increment_failed();
            return ActionOutcome::Failed(acteon_core::ActionError {
                code: "PROVIDER_NOT_FOUND".into(),
                message: format!("provider not found: {}", action.provider),
                retryable: false,
                attempts: 0,
            });
        };

        let (result, latency_us) = self
            .execute_provider(action, &provider, execution_admission, condition)
            .await;

        // Record per-provider metrics.
        match &result {
            ActionOutcome::Executed(_) => {
                self.provider_metrics
                    .record_success(action.provider.as_str(), latency_us);
            }
            ActionOutcome::Failed(err) => {
                self.provider_metrics.record_failure(
                    action.provider.as_str(),
                    latency_us,
                    &err.message,
                );
            }
            _ => {}
        }

        // Record result in circuit breaker.
        // Only retryable failures indicate provider health issues;
        // non-retryable errors (400, 401, 403) are client errors that
        // should not trip the circuit.
        if let Some(ref registry) = self.circuit_breakers
            && let Some(cb) = registry.get(action.provider.as_str())
        {
            let transition = match &result {
                ActionOutcome::Executed(_) => cb.record_success().await,
                ActionOutcome::Failed(err) if err.retryable => cb.record_failure().await,
                _ => None,
            };
            if transition.is_some() {
                self.metrics.increment_circuit_transitions();
            }
        }

        match &result {
            ActionOutcome::Executed(_) => self.metrics.increment_executed(),
            ActionOutcome::Failed(_) => self.metrics.increment_failed(),
            _ => {}
        }
        result
    }

    pub(super) async fn execute_planned_chain_action(
        &self,
        chain: &ChainState,
        step_path: &[String],
        attempt: u32,
        action: &Action,
    ) -> ActionOutcome {
        if !self.provider_execution.requires_authority() {
            return self.execute_action(action, None).await;
        }
        let refused = || {
            ActionOutcome::Failed(acteon_core::ActionError {
                code: "CHAIN_EXECUTION_AUTHORITY_REFUSED".into(),
                message: "Chain lacks qualified execution provenance".into(),
                retryable: false,
                attempts: 0,
            })
        };
        let Some(boundary) = &self.chain_execution else {
            return refused();
        };
        let Ok(job_id) = uuid::Uuid::parse_str(&chain.chain_id) else {
            return refused();
        };
        let identity =
            serde_json::to_vec(&(job_id, step_path, attempt)).expect("typed attempt serializes");
        let admission = crate::planned_chain::PlannedChainAdmission {
            boundary: boundary.as_ref(),
            chain,
            step_path,
            logical_attempt: uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL, &identity),
            job_id,
        };
        self.execute_action(action, Some(&admission)).await
    }

    pub(super) async fn observe_planned_chain_action(
        &self,
        chain: &ChainState,
        step_path: &[String],
        attempt: u32,
        action: &Action,
    ) -> Result<Option<ActionOutcome>, acteon_core::ActionError> {
        let refused = || acteon_core::ActionError {
            code: "CHAIN_OBSERVATION_REFUSED".into(),
            message: "Chain provider evidence could not be verified".into(),
            retryable: false,
            attempts: 0,
        };
        let boundary = self.chain_execution.as_ref().ok_or_else(refused)?;
        let selected = self
            .providers
            .get(action.provider.as_str())
            .ok_or_else(refused)?;
        let job_id = uuid::Uuid::parse_str(&chain.chain_id).map_err(|_| refused())?;
        let identity = serde_json::to_vec(&(job_id, step_path, attempt)).map_err(|_| refused())?;
        boundary
            .observe(acteon_executor::plan::engine::ChainProviderCall {
                namespace: &chain.namespace,
                tenant: &chain.tenant,
                job_id,
                chain_name: &chain.chain_name,
                origin: &chain.origin_action,
                step_path,
                logical_attempt: uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL, &identity),
                action,
                selected: &selected,
            })
            .await
    }

    pub(super) async fn invoke_provider(
        &self,
        action: &Action,
        selected: &Arc<dyn acteon_provider::DynProvider>,
        context: Option<&acteon_provider::DispatchContext>,
        origin: ProviderInvocationOrigin,
        execution_admission: Option<&dyn ProviderExecutionAdmission>,
        condition: Option<&ProviderDispatchCondition>,
    ) -> ActionOutcome {
        let authority = if let Some(admission) = execution_admission {
            match admission
                .observe(ProviderInvocation {
                    action,
                    selected,
                    context,
                    origin,
                    authority: None,
                })
                .await
            {
                Ok(Some(outcome)) => return outcome,
                Ok(None) => {}
                Err(error) => return ActionOutcome::Failed(error),
            }
            match admission
                .admit(ProviderInvocation {
                    action,
                    selected,
                    context,
                    origin,
                    authority: None,
                })
                .await
            {
                Ok(authority) => Some(authority),
                Err(error) => return ActionOutcome::Failed(error),
            }
        } else {
            None
        };
        if let Some(condition) = condition {
            match self.check_provider_condition(condition).await {
                Ok(Some(outcome)) => return outcome,
                Ok(None) => {}
                Err(_) => {
                    return ActionOutcome::Failed(acteon_core::ActionError {
                        code: "DISPATCH_CONDITION_UNAVAILABLE".into(),
                        message: "Provider dispatch condition could not be verified".into(),
                        retryable: false,
                        attempts: 0,
                    });
                }
            }
        }
        self.provider_execution
            .execute(ProviderInvocation {
                action,
                selected,
                context,
                origin,
                authority: authority.as_ref(),
            })
            .await
    }

    async fn check_provider_condition(
        &self,
        condition: &ProviderDispatchCondition,
    ) -> Result<Option<ActionOutcome>, GatewayError> {
        match condition {
            ProviderDispatchCondition::Dedup { key, ttl } => {
                if self.state.check_and_set(key, "1", *ttl).await? {
                    Ok(None)
                } else {
                    self.metrics.increment_deduplicated();
                    Ok(Some(ActionOutcome::Deduplicated))
                }
            }
            ProviderDispatchCondition::Throttle {
                key,
                max_count,
                window_seconds,
            } => {
                let used = self
                    .state
                    .increment(key, 1, Some(Duration::from_secs(*window_seconds)))
                    .await?;
                let used = u64::try_from(used)
                    .map_err(|_| GatewayError::Configuration("negative throttle counter".into()))?;
                if used <= *max_count {
                    Ok(None)
                } else {
                    self.metrics.increment_throttled();
                    Ok(Some(ActionOutcome::Throttled {
                        retry_after: Duration::from_secs(*window_seconds),
                    }))
                }
            }
        }
    }

    /// Resolve attachments (if any) and execute the provider, returning the
    /// outcome along with the execution latency in microseconds.
    async fn execute_provider(
        &self,
        action: &Action,
        provider: &Arc<dyn acteon_provider::DynProvider>,
        execution_admission: Option<&dyn ProviderExecutionAdmission>,
        condition: Option<&ProviderDispatchCondition>,
    ) -> (ActionOutcome, u64) {
        // Resolve attachments and use context-aware execution if applicable.
        let dispatch_ctx = if !action.attachments.is_empty() && provider.supports_attachments() {
            match self.resolve_attachments(action) {
                Ok(resolved) => Some(acteon_provider::DispatchContext {
                    attachments: resolved,
                }),
                Err(e) => {
                    self.metrics.increment_failed();
                    return (
                        ActionOutcome::Failed(acteon_core::ActionError {
                            code: "ATTACHMENT_ERROR".into(),
                            message: e.to_string(),
                            retryable: false,
                            attempts: 0,
                        }),
                        0,
                    );
                }
            }
        } else {
            None
        };

        let exec_start = self.clock.monotonic();
        let result = self
            .invoke_provider(
                action,
                provider,
                dispatch_ctx.as_ref(),
                ProviderInvocationOrigin::Dispatch,
                execution_admission,
                condition,
            )
            .await;
        let latency_us = u64::try_from(
            self.clock
                .monotonic()
                .saturating_sub(exec_start)
                .as_micros(),
        )
        .unwrap_or(u64::MAX);
        (result, latency_us)
    }
}
