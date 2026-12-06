use std::time::Duration;

use tracing::{debug, info, instrument, warn};

use acteon_core::{Action, ActionOutcome, StreamEvent, StreamEventType, compute_fingerprint};
use acteon_executor::{ProviderExecutionAdmission, ProviderInvocationOrigin};
use acteon_state::{KeyKind, StateKey};

use crate::error::GatewayError;

use super::{Gateway, ProviderDispatchCondition};

impl Gateway {
    /// Handle the deduplication verdict: check state, execute only if new.
    #[instrument(name = "gateway.handle_dedup", skip(self, action, execution_admission))]
    pub(super) async fn handle_dedup(
        &self,
        action: &Action,
        ttl_seconds: Option<u64>,
        execution_admission: Option<&dyn ProviderExecutionAdmission>,
    ) -> Result<ActionOutcome, GatewayError> {
        let dedup_key = action
            .dedup_key
            .as_deref()
            .unwrap_or_else(|| action.id.as_str());

        let state_key = StateKey::new(
            action.namespace.as_str(),
            action.tenant.as_str(),
            KeyKind::Dedup,
            dedup_key,
        );

        let ttl = ttl_seconds.map(Duration::from_secs);
        if execution_admission.is_some() {
            let condition = ProviderDispatchCondition::Dedup {
                key: state_key,
                ttl,
            };
            return Ok(self
                .execute_action_condition(action, execution_admission, Some(&condition))
                .await);
        }
        let is_new = self.state.check_and_set(&state_key, "1", ttl).await?;

        if is_new {
            Ok(self.execute_action(action, execution_admission).await)
        } else {
            self.metrics.increment_deduplicated();
            Ok(ActionOutcome::Deduplicated)
        }
    }

    /// Handle the reroute verdict: execute with the target provider.
    #[instrument(name = "gateway.handle_reroute", skip(self, action, execution_admission), fields(%target_provider))]
    pub(super) async fn handle_reroute(
        &self,
        action: &Action,
        target_provider: &str,
        execution_admission: Option<&dyn ProviderExecutionAdmission>,
    ) -> Result<ActionOutcome, GatewayError> {
        let provider = self
            .providers
            .get(target_provider)
            .ok_or_else(|| GatewayError::ProviderNotFound(target_provider.to_owned()))?;

        let exec_start = self.clock.monotonic();
        let result = self
            .invoke_provider(
                action,
                &provider,
                None,
                ProviderInvocationOrigin::Reroute,
                execution_admission,
                None,
            )
            .await;
        let latency_us = u64::try_from(
            self.clock
                .monotonic()
                .saturating_sub(exec_start)
                .as_micros(),
        )
        .unwrap_or(u64::MAX);

        // Record per-provider metrics for the reroute target.
        match &result {
            ActionOutcome::Executed(_) => {
                self.provider_metrics
                    .record_success(target_provider, latency_us);
            }
            ActionOutcome::Failed(err) => {
                self.provider_metrics
                    .record_failure(target_provider, latency_us, &err.message);
            }
            _ => {}
        }

        match &result {
            ActionOutcome::Executed(resp) => {
                self.metrics.increment_rerouted();
                Ok(ActionOutcome::Rerouted {
                    original_provider: action.provider.to_string(),
                    new_provider: target_provider.to_owned(),
                    response: resp.clone(),
                })
            }
            ActionOutcome::Failed(_) => {
                self.metrics.increment_failed();
                Ok(result)
            }
            _ => Ok(result),
        }
    }

    /// Handle the throttle verdict: counter-based rate limiting.
    ///
    /// Uses the state store to maintain a sliding-window counter per rule name
    /// (scoped to namespace+tenant via [`StateKey`]). If the counter is within
    /// `max_count`, the action executes; otherwise it is throttled. On state
    /// store errors the method fails closed before provider execution.
    #[instrument(name = "gateway.handle_throttle", skip(self, action, execution_admission), fields(%rule, %max_count, %window_seconds))]
    pub(super) async fn handle_throttle(
        &self,
        action: &Action,
        rule: &str,
        max_count: u64,
        window_seconds: u64,
        execution_admission: Option<&dyn ProviderExecutionAdmission>,
    ) -> Result<ActionOutcome, GatewayError> {
        let key = StateKey::new(
            action.namespace.as_str(),
            action.tenant.as_str(),
            KeyKind::RateLimit,
            rule,
        );
        let ttl = Some(Duration::from_secs(window_seconds));
        if execution_admission.is_some() {
            let condition = ProviderDispatchCondition::Throttle {
                key,
                max_count,
                window_seconds,
            };
            return Ok(self
                .execute_action_condition(action, execution_admission, Some(&condition))
                .await);
        }

        // A missing counter cannot authorize another effect.
        let new_count = self.state.increment(&key, 1, ttl).await?;
        let used = u64::try_from(new_count)
            .map_err(|_| GatewayError::Configuration("negative throttle counter".into()))?;

        if used <= max_count {
            Ok(self.execute_action(action, execution_admission).await)
        } else {
            self.metrics.increment_throttled();
            Ok(ActionOutcome::Throttled {
                retry_after: Duration::from_secs(window_seconds),
            })
        }
    }

    /// Handle the state machine verdict: track event lifecycle.
    #[allow(clippy::too_many_lines)]
    #[instrument(name = "gateway.handle_state_machine", skip_all)]
    pub(super) async fn handle_state_machine(
        &self,
        action: &Action,
        state_machine_name: &str,
        fingerprint_fields: &[String],
    ) -> Result<ActionOutcome, GatewayError> {
        let state_machine = self.state_machines.get(state_machine_name).ok_or_else(|| {
            GatewayError::Configuration(format!("state machine not found: {state_machine_name}"))
        })?;

        // Compute fingerprint from action fields
        let fingerprint = if let Some(fp) = &action.fingerprint {
            fp.clone()
        } else {
            compute_fingerprint(action, fingerprint_fields)
        };

        // Acquire a lock on the fingerprint to prevent race conditions
        // between different actions affecting the same entity
        let lock_name = format!(
            "state:{}:{}:{}",
            action.namespace, action.tenant, fingerprint
        );
        let guard = self
            .lock
            .acquire(&lock_name, Duration::from_secs(30), Duration::from_secs(5))
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;

        // Get current state from state store
        let state_key = StateKey::new(
            action.namespace.as_str(),
            action.tenant.as_str(),
            KeyKind::EventState,
            &fingerprint,
        );

        let current_state = match self.state.get(&state_key).await? {
            Some(raw_val) => {
                // Decrypt if encrypted, then parse stored state JSON.
                let val = self.decrypt_state_value(&raw_val).unwrap_or(raw_val);
                if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&val) {
                    parsed
                        .get("state")
                        .and_then(|s| s.as_str())
                        .unwrap_or(&state_machine.initial_state)
                        .to_string()
                } else {
                    val
                }
            }
            None => state_machine.initial_state.clone(),
        };

        // Determine the target state from the action's status or use current state
        let target_state = action
            .status
            .clone()
            .unwrap_or_else(|| current_state.clone());

        // Validate state transition
        let (new_state, notify) = if current_state == target_state {
            // No transition needed
            (current_state.clone(), false)
        } else if state_machine.is_transition_allowed(&current_state, &target_state) {
            let transition = state_machine.get_transition(&current_state, &target_state);
            let should_notify = transition.is_some_and(|t| t.on_transition.notify);
            (target_state, should_notify)
        } else {
            debug!(
                from = %current_state,
                to = %target_state,
                "invalid state transition, keeping current state"
            );
            (current_state.clone(), false)
        };

        // Store updated state (encrypted if encryptor is configured)
        let state_value = serde_json::json!({
            "state": &new_state,
            "fingerprint": &fingerprint,
            "updated_at": self.clock.now().to_rfc3339(),
            "action_type": &action.action_type,
        });
        let state_value_str = self.encrypt_state_value(&state_value.to_string())?;
        self.state.set(&state_key, &state_value_str, None).await?;

        // Update active events index for inhibition lookups
        let active_key = StateKey::new(
            action.namespace.as_str(),
            action.tenant.as_str(),
            KeyKind::ActiveEvents,
            &action.action_type,
        );
        let active_value = serde_json::json!({
            "state": &new_state,
            "fingerprint": &fingerprint,
        });
        let active_value_str = self.encrypt_state_value(&active_value.to_string())?;
        self.state.set(&active_key, &active_value_str, None).await?;

        // Create timeout entry if the new state has a configured timeout
        if let Some(timeout_config) = state_machine.get_timeout_for_state(&new_state) {
            #[allow(clippy::cast_possible_wrap)]
            let expires_at =
                self.clock.now() + chrono::Duration::seconds(timeout_config.after_seconds as i64);
            let timeout_key = StateKey::new(
                action.namespace.as_str(),
                action.tenant.as_str(),
                KeyKind::EventTimeout,
                &fingerprint,
            );
            let timeout_value = serde_json::json!({
                "fingerprint": &fingerprint,
                "state_machine": state_machine_name,
                "current_state": &new_state,
                "transition_to": &timeout_config.transition_to,
                "expires_at": expires_at.to_rfc3339(),
                "created_at": self.clock.now().to_rfc3339(),
                "trace_context": &action.trace_context,
            });
            let timeout_value_str = self.encrypt_state_value(&timeout_value.to_string())?;
            self.state
                .set(&timeout_key, &timeout_value_str, None)
                .await?;

            // Add to timeout index for efficient O(log N) queries
            self.state
                .index_timeout(&timeout_key, expires_at.timestamp_millis())
                .await?;

            debug!(
                fingerprint = %fingerprint,
                state = %new_state,
                timeout_seconds = timeout_config.after_seconds,
                "created timeout entry"
            );
        } else {
            // Clear any existing timeout if the new state has no timeout
            let timeout_key = StateKey::new(
                action.namespace.as_str(),
                action.tenant.as_str(),
                KeyKind::EventTimeout,
                &fingerprint,
            );
            let _ = self.state.delete(&timeout_key).await;
            // Also remove from index (ignore errors if not present)
            let _ = self.state.remove_timeout_index(&timeout_key).await;
        }

        // Release the fingerprint lock
        guard
            .release()
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;

        // Emit a top-level ActionStatusChanged so /v1/subscribe consumers
        // see dispatch-driven transitions without parsing the nested
        // ActionDispatched.outcome. Only fire on real transitions —
        // no-ops (target == current) would be noise.
        if current_state != new_state {
            self.emit_stream_event(StreamEvent {
                id: uuid::Uuid::now_v7().to_string(),
                timestamp: self.clock.now(),
                event_type: StreamEventType::ActionStatusChanged {
                    action_id: action.id.to_string(),
                    fingerprint: fingerprint.clone(),
                    state_machine: state_machine_name.to_string(),
                    previous_status: current_state.clone(),
                    new_status: new_state.clone(),
                },
                namespace: action.namespace.to_string(),
                tenant: action.tenant.to_string(),
                action_type: Some(action.action_type.clone()),
                action_id: Some(action.id.to_string()),
            });
        }

        Ok(ActionOutcome::StateChanged {
            fingerprint,
            previous_state: current_state,
            new_state,
            notify,
        })
    }

    /// Handle the group verdict: add event to group for batched notification.
    #[instrument(name = "gateway.handle_group", skip_all)]
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn handle_group(
        &self,
        action: &Action,
        group_by: &[String],
        group_wait_seconds: u64,
        group_interval_seconds: u64,
        repeat_interval_seconds: Option<u64>,
        max_group_size: usize,
    ) -> Result<ActionOutcome, GatewayError> {
        let (group_id, group_key, group_size, notify_at) = self
            .group_manager
            .add_to_group(
                action,
                group_by,
                group_wait_seconds,
                group_interval_seconds,
                repeat_interval_seconds,
                max_group_size,
                self.state.as_ref(),
                self.payload_encryptor.as_deref(),
            )
            .await?;

        self.emit_stream_event(StreamEvent {
            id: uuid::Uuid::now_v7().to_string(),
            timestamp: self.clock.now(),
            event_type: StreamEventType::GroupEventAdded {
                group_id: group_id.clone(),
                group_key: group_key.clone(),
                event_count: group_size,
            },
            namespace: action.namespace.to_string(),
            tenant: action.tenant.to_string(),
            action_type: Some(action.action_type.clone()),
            action_id: Some(action.id.to_string()),
        });

        Ok(ActionOutcome::Grouped {
            group_id,
            group_size,
            notify_at,
        })
    }

    /// Maximum allowed delay for scheduled actions (7 days).
    ///
    /// Prevents unbounded state store growth from actions scheduled far into the
    /// future. Rules should use reasonable delays; anything longer than a week is
    /// likely a misconfiguration.
    const MAX_SCHEDULE_DELAY_SECONDS: u64 = 7 * 24 * 60 * 60;

    /// Handle the schedule verdict: store the action for delayed execution.
    ///
    /// The action is persisted in the state store with a `ScheduledAction` key
    /// and indexed in the `PendingScheduled` index for efficient polling by the
    /// background processor. Active records persist until acknowledged; completed
    /// records receive a retention TTL and orphan discovery indexes are repaired.
    #[instrument(
        name = "gateway.handle_schedule",
        skip(self, action),
        fields(delay_seconds)
    )]
    pub(super) async fn handle_schedule(
        &self,
        action: &Action,
        delay_seconds: u64,
    ) -> Result<ActionOutcome, GatewayError> {
        // Validate delay bounds.
        if delay_seconds == 0 {
            return Err(GatewayError::Configuration(
                "scheduled delay must be at least 1 second".to_string(),
            ));
        }
        if delay_seconds > Self::MAX_SCHEDULE_DELAY_SECONDS {
            return Err(GatewayError::Configuration(format!(
                "scheduled delay {delay_seconds}s exceeds maximum of {}s (7 days)",
                Self::MAX_SCHEDULE_DELAY_SECONDS
            )));
        }

        // Reject re-scheduling of already-scheduled actions to prevent infinite loops.
        if action
            .payload
            .get("_scheduled_dispatch")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
        {
            warn!(
                action_id = %action.id,
                "rejecting re-schedule of already-scheduled action"
            );
            return Err(GatewayError::Configuration(
                "cannot re-schedule an already-scheduled action".to_string(),
            ));
        }

        let now = self.clock.now();
        #[allow(clippy::cast_possible_wrap)]
        let scheduled_for = now + chrono::Duration::seconds(delay_seconds as i64);
        let action_id = uuid::Uuid::new_v4().to_string();

        // Active deliveries remain durable until an outcome is persisted. A
        // lost discovery-index write is repaired by the cleanup worker.
        let ttl = None;

        // Persist the scheduled action data.
        let sched_key = StateKey::new(
            action.namespace.as_str(),
            action.tenant.as_str(),
            KeyKind::ScheduledAction,
            &action_id,
        );
        let sched_data = serde_json::json!({
            "action_id": &action_id,
            "action": action,
            "scheduled_for": scheduled_for.to_rfc3339(),
            "created_at": now.to_rfc3339(),
        });
        let sched_value = self.encrypt_state_value(&sched_data.to_string())?;
        self.state.set(&sched_key, &sched_value, ttl).await?;

        // Add to pending scheduled index using the timeout index mechanism.
        let pending_key = StateKey::new(
            action.namespace.as_str(),
            action.tenant.as_str(),
            KeyKind::PendingScheduled,
            &action_id,
        );
        self.state
            .set(
                &pending_key,
                &scheduled_for.timestamp_millis().to_string(),
                ttl,
            )
            .await?;
        self.state
            .index_timeout(&pending_key, scheduled_for.timestamp_millis())
            .await?;

        self.metrics.increment_scheduled();

        info!(
            action_id = %action_id,
            scheduled_for = %scheduled_for,
            delay_seconds = delay_seconds,
            "action scheduled for delayed execution"
        );

        Ok(ActionOutcome::Scheduled {
            action_id,
            scheduled_for,
        })
    }
}
