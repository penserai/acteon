use std::collections::HashMap;
use std::time::Duration;

use chrono::{DateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};

use crate::outcome::{ActionError, ActionOutcome, ProviderResponse, ResponseStatus};

/// A real-time event emitted by the gateway for SSE streaming.
///
/// Each event carries enough metadata for client-side filtering by
/// namespace, tenant, action type, and outcome category.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamEvent {
    /// Unique event identifier (`UUIDv7`). Used as the SSE `id` field
    /// to support `Last-Event-ID` reconnection. The embedded timestamp
    /// enables efficient range-based catch-up queries on reconnect.
    pub id: String,
    /// When the event was emitted.
    pub timestamp: DateTime<Utc>,
    /// The specific event payload.
    #[serde(flatten)]
    pub event_type: StreamEventType,
    /// Namespace of the originating action or background task.
    pub namespace: String,
    /// Tenant of the originating action or background task.
    pub tenant: String,
    /// Action type discriminator, when applicable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_type: Option<String>,
    /// Action ID, when the event originates from a dispatch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_id: Option<String>,
}

/// The type-specific payload of a [`StreamEvent`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamEventType {
    /// An action was dispatched through the gateway pipeline.
    ActionDispatched {
        /// The outcome of the dispatch.
        outcome: ActionOutcome,
        /// The target provider.
        provider: String,
    },
    /// An event group was flushed (batched notification sent).
    GroupFlushed {
        /// The group identifier.
        group_id: String,
        /// Number of events in the flushed group.
        event_count: usize,
    },
    /// A state machine timeout fired.
    Timeout {
        /// Fingerprint of the timed-out event.
        fingerprint: String,
        /// Name of the state machine.
        state_machine: String,
        /// State before the timeout transition.
        previous_state: String,
        /// State after the timeout transition.
        new_state: String,
    },
    /// A task chain step was advanced.
    ChainAdvanced {
        /// The chain execution ID.
        chain_id: String,
    },
    /// An action requires human approval.
    ApprovalRequired {
        /// The approval request ID.
        approval_id: String,
    },
    /// A scheduled action has reached its dispatch time.
    ScheduledActionDue {
        /// The scheduled action ID.
        action_id: String,
    },
    /// A chain step completed (successfully or via skip).
    ChainStepCompleted {
        /// The chain execution ID.
        chain_id: String,
        /// Name of the completed step.
        step_name: String,
        /// Index of the completed step (0-based).
        step_index: usize,
        /// Whether the step succeeded.
        success: bool,
        /// Name of the next step to execute, if any.
        #[serde(skip_serializing_if = "Option::is_none")]
        next_step: Option<String>,
    },
    /// A chain execution reached a terminal state.
    ChainCompleted {
        /// The chain execution ID.
        chain_id: String,
        /// Terminal status: `completed`, `failed`, `cancelled`, `timed_out`.
        status: String,
        /// The execution path taken through the chain.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        execution_path: Vec<String>,
    },
    /// An event was added to a group.
    GroupEventAdded {
        /// The group identifier.
        group_id: String,
        /// The group key used for aggregation.
        group_key: String,
        /// Current number of events in the group after this addition.
        event_count: usize,
    },
    /// An event group was resolved (manually or after flush).
    GroupResolved {
        /// The group identifier.
        group_id: String,
        /// The group key.
        group_key: String,
    },
    /// An approval request was resolved (approved or rejected).
    ApprovalResolved {
        /// The approval ID.
        approval_id: String,
        /// The decision: `"approved"` or `"rejected"`.
        decision: String,
    },
    /// A state machine transition occurred for an action's entity.
    ///
    /// Distinct from [`Self::Timeout`] (which is auto-fired by the
    /// background reaper). `ActionStatusChanged` covers
    /// dispatch-driven transitions — manual operator overrides,
    /// rule-driven state moves, and the regular dispatch pipeline.
    ///
    /// Design doc section 3 calls for both events so subscribers
    /// can tell timeout-driven changes from dispatch-driven ones
    /// without parsing the previous/new state pair.
    ActionStatusChanged {
        /// The action ID whose entity transitioned.
        action_id: String,
        /// Fingerprint of the entity in the state machine.
        fingerprint: String,
        /// The state machine name.
        state_machine: String,
        /// State before the transition.
        previous_status: String,
        /// State after the transition.
        new_status: String,
    },
    /// An A2A Task transitioned to a new state. The transition's
    /// driving message (if any) is on the task's status row, not
    /// duplicated on the event — SSE consumers fetch the task to see
    /// the message body.
    TaskTransitioned {
        /// The task that transitioned.
        task_id: String,
        /// State before the transition.
        from: crate::TaskState,
        /// State after the transition.
        to: crate::TaskState,
    },
    /// An A2A Task got a new message appended to its history.
    TaskHistoryAppended {
        /// The task that received the message.
        task_id: String,
        /// The appended message's id.
        message_id: String,
    },
    /// An A2A Task artifact was updated (created, appended to, or
    /// closed). `last_chunk = true` marks the artifact's final chunk;
    /// the artifact-stream gatekeeper guarantees no further updates
    /// follow.
    TaskArtifactUpdated {
        /// The task that owns the artifact.
        task_id: String,
        /// The artifact's id.
        artifact_id: String,
        /// True if this is the final chunk for the artifact.
        last_chunk: bool,
    },
    /// Unknown event type (forward compatibility catch-all).
    ///
    /// Older clients that encounter a new event type they don't recognize
    /// will deserialize it as `Unknown` instead of failing.
    #[serde(other)]
    Unknown,
}

/// Sanitize an [`ActionOutcome`] for safe inclusion in SSE stream events.
///
/// Strips sensitive fields that should not be broadcast to subscribers:
/// - `ProviderResponse.body` is replaced with `null` (may contain PII or secrets)
/// - `ProviderResponse.headers` are cleared (may contain auth tokens)
/// - `PendingApproval` URLs are redacted (HMAC-signed tokens that grant approval power)
#[must_use]
pub fn sanitize_outcome(outcome: &ActionOutcome) -> ActionOutcome {
    match outcome {
        ActionOutcome::Executed(resp) => ActionOutcome::Executed(ProviderResponse {
            status: resp.status.clone(),
            body: serde_json::Value::Null,
            headers: HashMap::new(),
        }),
        ActionOutcome::Rerouted {
            original_provider,
            new_provider,
            response,
        } => ActionOutcome::Rerouted {
            original_provider: original_provider.clone(),
            new_provider: new_provider.clone(),
            response: ProviderResponse {
                status: response.status.clone(),
                body: serde_json::Value::Null,
                headers: HashMap::new(),
            },
        },
        ActionOutcome::PendingApproval {
            approval_id,
            expires_at,
            notification_sent,
            ..
        } => ActionOutcome::PendingApproval {
            approval_id: approval_id.clone(),
            expires_at: *expires_at,
            approve_url: "[redacted]".into(),
            reject_url: "[redacted]".into(),
            notification_sent: *notification_sent,
        },
        other => other.clone(),
    }
}

/// Outcome category string for filtering. Derived from [`ActionOutcome`].
///
/// Returns a short lowercase label suitable for query-parameter filtering.
#[must_use]
pub fn outcome_category(outcome: &ActionOutcome) -> &'static str {
    match outcome {
        ActionOutcome::Executed(_) => "executed",
        ActionOutcome::Deduplicated => "deduplicated",
        ActionOutcome::Suppressed { .. } => "suppressed",
        ActionOutcome::Rerouted { .. } => "rerouted",
        ActionOutcome::Throttled { .. } => "throttled",
        ActionOutcome::Failed(_) => "failed",
        ActionOutcome::ProviderPending(_) => "provider_pending",
        ActionOutcome::Grouped { .. } => "grouped",
        ActionOutcome::StateChanged { .. } => "state_changed",
        ActionOutcome::PendingApproval { .. } => "pending_approval",
        ActionOutcome::ChainStarted { .. } => "chain_started",
        ActionOutcome::DryRun { .. } => "dry_run",
        ActionOutcome::CircuitOpen { .. } => "circuit_open",
        ActionOutcome::Scheduled { .. } => "scheduled",
        ActionOutcome::RecurringCreated { .. } => "recurring_created",
        ActionOutcome::QuotaExceeded { .. } => "quota_exceeded",
        ActionOutcome::Silenced { .. } => "silenced",
        ActionOutcome::Muted { .. } => "muted",
    }
}

/// Extract the embedded timestamp from a `UUIDv7` event ID.
///
/// Returns `None` if the string is not a valid UUID or does not contain
/// a `UUIDv7` timestamp.
#[must_use]
pub fn timestamp_from_event_id(id: &str) -> Option<DateTime<Utc>> {
    let uuid = uuid::Uuid::parse_str(id).ok()?;
    let ts = uuid.get_timestamp()?;
    let (secs, nanos) = ts.to_unix();
    Utc.timestamp_opt(secs.cast_signed(), nanos).single()
}

/// Reconstruct an [`ActionOutcome`] from an audit record's `outcome` tag
/// and `outcome_details` JSON.
///
/// This is a best-effort reconstruction for SSE replay. Some information
/// (e.g. full provider response bodies) is intentionally not stored in
/// audit records, so the reconstructed outcome will have sanitized/empty
/// values for those fields.
///
/// Returns `None` for unrecognized outcome tags (graceful degradation).
#[must_use]
pub fn reconstruct_outcome(
    outcome_tag: &str,
    details: &serde_json::Value,
) -> Option<ActionOutcome> {
    match outcome_tag {
        "executed" => {
            let status_str = details.get("status")?.as_str()?;
            let status = match status_str {
                "Success" => ResponseStatus::Success,
                "Failure" => ResponseStatus::Failure,
                "Partial" => ResponseStatus::Partial,
                _ => return None,
            };
            Some(ActionOutcome::Executed(ProviderResponse {
                status,
                body: serde_json::Value::Null,
                headers: HashMap::new(),
            }))
        }
        "suppressed" => {
            let rule = details.get("rule")?.as_str()?.to_owned();
            Some(ActionOutcome::Suppressed { rule })
        }
        "failed" => {
            let code = details.get("code")?.as_str()?.to_owned();
            let message = details.get("message")?.as_str()?.to_owned();
            let retryable = details.get("retryable")?.as_bool()?;
            let attempts = u32::try_from(details.get("attempts")?.as_u64()?).ok()?;
            Some(ActionOutcome::Failed(ActionError {
                code,
                message,
                retryable,
                attempts,
            }))
        }
        "rerouted" => {
            let original_provider = details.get("original_provider")?.as_str()?.to_owned();
            let new_provider = details.get("new_provider")?.as_str()?.to_owned();
            Some(ActionOutcome::Rerouted {
                original_provider,
                new_provider,
                response: ProviderResponse {
                    status: ResponseStatus::Success,
                    body: serde_json::Value::Null,
                    headers: HashMap::new(),
                },
            })
        }
        "throttled" => {
            let secs = details.get("retry_after_secs")?.as_u64()?;
            Some(ActionOutcome::Throttled {
                retry_after: Duration::from_secs(secs),
            })
        }
        "deduplicated" => Some(ActionOutcome::Deduplicated),
        "grouped" => {
            let group_id = details.get("group_id")?.as_str()?.to_owned();
            let group_size = usize::try_from(details.get("group_size")?.as_u64()?).ok()?;
            let notify_at_str = details.get("notify_at")?.as_str()?;
            let notify_at = notify_at_str.parse::<DateTime<Utc>>().ok()?;
            Some(ActionOutcome::Grouped {
                group_id,
                group_size,
                notify_at,
            })
        }
        "state_changed" => {
            let fingerprint = details.get("fingerprint")?.as_str()?.to_owned();
            let previous_state = details.get("previous_state")?.as_str()?.to_owned();
            let new_state = details.get("new_state")?.as_str()?.to_owned();
            let notify = details.get("notify")?.as_bool()?;
            Some(ActionOutcome::StateChanged {
                fingerprint,
                previous_state,
                new_state,
                notify,
            })
        }
        other => reconstruct_governance_outcome(other, details),
    }
}

fn reconstruct_governance_outcome(
    outcome_tag: &str,
    details: &serde_json::Value,
) -> Option<ActionOutcome> {
    match outcome_tag {
        "pending_approval" => {
            let approval_id = details.get("approval_id")?.as_str()?.to_owned();
            let expires_at_str = details.get("expires_at")?.as_str()?;
            let expires_at = expires_at_str.parse::<DateTime<Utc>>().ok()?;
            let notification_sent = details.get("notification_sent")?.as_bool()?;
            Some(ActionOutcome::PendingApproval {
                approval_id,
                expires_at,
                approve_url: "[redacted]".into(),
                reject_url: "[redacted]".into(),
                notification_sent,
            })
        }
        "chain_started" => {
            let chain_id = details.get("chain_id")?.as_str()?.to_owned();
            let chain_name = details.get("chain_name")?.as_str()?.to_owned();
            let total_steps = usize::try_from(details.get("total_steps")?.as_u64()?).ok()?;
            let first_step = details.get("first_step")?.as_str()?.to_owned();
            Some(ActionOutcome::ChainStarted {
                chain_id,
                chain_name,
                total_steps,
                first_step,
            })
        }
        "circuit_open" => {
            let provider = details.get("provider")?.as_str()?.to_owned();
            let fallback_chain = details
                .get("fallback_chain")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            Some(ActionOutcome::CircuitOpen {
                provider,
                fallback_chain,
            })
        }
        "scheduled" => {
            let action_id = details.get("action_id")?.as_str()?.to_owned();
            let scheduled_for_str = details.get("scheduled_for")?.as_str()?;
            let scheduled_for = scheduled_for_str.parse::<DateTime<Utc>>().ok()?;
            Some(ActionOutcome::Scheduled {
                action_id,
                scheduled_for,
            })
        }
        "muted" => {
            let interval = details.get("interval")?.as_str()?.to_owned();
            let reason = details.get("reason")?.as_str()?.to_owned();
            let matched_rule = details
                .get("matched_rule")
                .and_then(|v| v.as_str())
                .map(String::from);
            Some(ActionOutcome::Muted {
                interval,
                reason,
                matched_rule,
            })
        }
        "silenced" => {
            let silence_id = details.get("silence_id")?.as_str()?.to_owned();
            let matched_rule = details
                .get("matched_rule")
                .and_then(|v| v.as_str())
                .map(String::from);
            Some(ActionOutcome::Silenced {
                silence_id,
                matched_rule,
            })
        }
        "recurring_created" => {
            let recurring_id = details.get("recurring_id")?.as_str()?.to_owned();
            let cron_expr = details.get("cron_expr")?.as_str()?.to_owned();
            let next_execution_at = details
                .get("next_execution_at")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<DateTime<Utc>>().ok());
            Some(ActionOutcome::RecurringCreated {
                recurring_id,
                cron_expr,
                next_execution_at,
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests;
