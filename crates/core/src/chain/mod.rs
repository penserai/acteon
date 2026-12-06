#![allow(clippy::wildcard_imports)]

use std::collections::{HashMap, HashSet, VecDeque};

mod config;
mod state;

#[cfg(test)]
mod tests;

use config::default_chain_version;
pub use config::*;
pub use state::*;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::Caller;

/// Failure policy applied at the chain level when a step fails.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChainFailurePolicy {
    /// Abort the chain and mark it as failed.
    #[default]
    Abort,
    /// Abort the chain without sending the failure to the DLQ.
    AbortNoDlq,
}

/// Per-step failure policy override.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepFailurePolicy {
    /// Abort the chain on this step's failure.
    Abort,
    /// Skip this step and continue to the next.
    Skip,
    /// Push the failure to the DLQ and abort the chain.
    Dlq,
}

/// Backoff strategy for step retry policies.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetryBackoffStrategy {
    /// Constant delay: `backoff_ms` on every retry.
    #[default]
    Fixed,
    /// Linear delay: `backoff_ms * attempt`.
    Linear,
    /// Exponential delay: `backoff_ms * 2^(attempt-1)`.
    Exponential,
}

/// Per-step retry policy with configurable backoff.
///
/// When a step fails with a retryable error, the chain re-schedules the step
/// up to `max_retries` additional times with a delay computed from the backoff
/// strategy. The step's `on_failure` policy only fires after all retries are
/// exhausted.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetryPolicy {
    /// Maximum number of additional attempts (e.g., 3 means up to 4 total executions).
    pub max_retries: u32,
    /// Base backoff delay in milliseconds.
    #[serde(default = "default_retry_backoff_ms")]
    pub backoff_ms: u64,
    /// Backoff scaling strategy.
    #[serde(default)]
    pub strategy: RetryBackoffStrategy,
    /// Optional random jitter (`0..=jitter_ms`) added to each delay.
    #[serde(default)]
    pub jitter_ms: Option<u64>,
}

fn default_retry_backoff_ms() -> u64 {
    1000
}

impl RetryPolicy {
    /// Compute the delay in milliseconds for a given attempt number (1-based).
    #[must_use]
    pub fn compute_delay_ms(&self, attempt: u32) -> u64 {
        let base = match self.strategy {
            RetryBackoffStrategy::Fixed => self.backoff_ms,
            RetryBackoffStrategy::Linear => self.backoff_ms.saturating_mul(u64::from(attempt)),
            RetryBackoffStrategy::Exponential => self
                .backoff_ms
                .saturating_mul(2u64.saturating_pow(attempt.saturating_sub(1))),
        };
        if let Some(jitter) = self.jitter_ms {
            // Deterministic in tests; in production the caller can add randomness.
            base.saturating_add(jitter / 2)
        } else {
            base
        }
    }
}

/// Record of a single step execution attempt.
///
/// A step may have multiple attempts when a [`RetryPolicy`] is configured.
/// The full list of attempts is stored in [`ChainState::step_history`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepAttempt {
    /// 1-based attempt number.
    pub attempt: u32,
    /// When this attempt started executing.
    pub started_at: DateTime<Utc>,
    /// When this attempt finished.
    pub completed_at: DateTime<Utc>,
    /// Whether the attempt succeeded.
    pub success: bool,
    /// Response body from the provider (if successful).
    pub response_body: Option<serde_json::Value>,
    /// Error message (if failed).
    pub error: Option<String>,
    /// Wall-clock duration in milliseconds.
    pub duration_ms: u64,
}

/// Join policy for parallel step groups.
///
/// Determines when a parallel group is considered complete.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParallelJoinPolicy {
    /// Wait for all sub-steps to complete.
    #[default]
    All,
    /// Return as soon as the first sub-step succeeds.
    Any,
}

/// Failure handling policy for parallel step groups.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParallelFailurePolicy {
    /// Cancel remaining sub-steps on the first failure.
    #[default]
    FailFast,
    /// Run all sub-steps and aggregate results, even if some fail.
    BestEffort,
}

/// Configuration for a group of steps that execute concurrently within a
/// single parent step.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParallelStepGroup {
    /// Sub-steps to execute concurrently.
    pub steps: Vec<ChainStepConfig>,
    /// When the group is considered complete.
    #[serde(default)]
    pub join: ParallelJoinPolicy,
    /// How failures within the group are handled.
    #[serde(default)]
    pub on_failure: ParallelFailurePolicy,
    /// Optional timeout in seconds for the entire parallel group.
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
    /// Optional maximum number of sub-steps executing concurrently.
    ///
    /// When set, sub-steps are dispatched in batches of this size using
    /// bounded concurrency. `None` (default) means all sub-steps run at once.
    #[serde(default)]
    pub max_concurrency: Option<usize>,
}

/// Runtime tracking state for a parallel step group execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParallelExecutionState {
    /// Name of the parent parallel step.
    pub step_name: String,
    /// Index of the parent step in the chain.
    pub step_index: usize,
    /// Status of each sub-step, keyed by sub-step name.
    pub sub_steps: HashMap<String, ParallelSubStepStatus>,
    /// When the parallel group started executing.
    pub started_at: DateTime<Utc>,
    /// When the parallel group will time out.
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
}

/// Status of an individual sub-step within a parallel group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParallelSubStepStatus {
    /// Sub-step has not started yet.
    Pending,
    /// Sub-step is currently executing.
    Running,
    /// Sub-step completed successfully.
    Completed,
    /// Sub-step failed.
    Failed,
    /// Sub-step was cancelled (e.g., due to `fail_fast` or `any` join).
    Cancelled,
}

/// Configuration for a durable timer step.
///
/// A timer step pauses the chain — consuming no resources while waiting —
/// until the timer fires, then advances to the next step. Exactly one of
/// `duration_seconds` or `until` must be set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimerStepConfig {
    /// Sleep for this many seconds from when the step is reached.
    #[serde(default)]
    pub duration_seconds: Option<u64>,
    /// Sleep until this absolute timestamp.
    #[serde(default)]
    pub until: Option<DateTime<Utc>>,
}

/// Configuration for a wait-for-signal step.
///
/// The chain pauses at this step until an external signal with the given
/// name is delivered via `POST /v1/executions/{id}/signal/{name}`. Signals
/// delivered before the chain reaches the step are buffered and consumed
/// immediately. The signal payload becomes the step's response body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignalStepConfig {
    /// Name of the signal to wait for.
    pub signal_name: String,
    /// Optional timeout in seconds. When it elapses without a signal the
    /// step times out (subject to `on_timeout` / the step's failure policy).
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
    /// Optional step name to jump to when the wait times out. When unset,
    /// a timeout is treated as a step failure and the step's `on_failure`
    /// policy applies.
    #[serde(default)]
    pub on_timeout: Option<String>,
}

/// Configuration for a worker-queue step.
///
/// Instead of executing an in-process provider, the step enqueues a task on
/// a named queue. External workers poll the queue (`POST
/// /v1/queues/{queue}/poll`), execute the task, and report the result back;
/// the chain resumes with the worker's result as the step's response body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerStepConfig {
    /// Name of the worker queue to enqueue on.
    pub queue: String,
    /// Action type delivered to the worker (defaults to the step name).
    #[serde(default)]
    pub action_type: Option<String>,
    /// Optional timeout in seconds for the worker to complete the task.
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
    /// Maximum delivery attempts before the task fails terminally
    /// (default: 3). Lease expiry and retryable failures re-queue the task
    /// until this budget is exhausted.
    #[serde(default)]
    pub max_attempts: Option<u32>,
}

/// Configuration for a chain step that emits a new action through the full
/// Acteon dispatch pipeline.
///
/// Unlike a provider step, a dispatch step re-evaluates rules, quotas,
/// deduplication, approvals, routing, and audit for the emitted action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DispatchStepConfig {
    /// Initial provider placed on the emitted action. Rules may reroute it.
    pub provider: String,
    /// Action type placed on the emitted action.
    pub action_type: String,
    /// Optional template for the emitted action's deduplication key.
    #[serde(default)]
    pub dedup_key: Option<String>,
    /// Copy metadata labels from the chain's origin action.
    #[serde(default = "default_true")]
    pub inherit_metadata: bool,
}

fn default_true() -> bool {
    true
}

/// The kind of work a chain step performs — a borrowed, tagged view over
/// the mutually-exclusive step-kind fields of [`ChainStepConfig`].
///
/// The step configuration keeps its flat, optional-field wire shape (so
/// TOML/YAML/JSON definitions and persisted snapshots are unchanged), but
/// engine code should dispatch through [`ChainStepConfig::kind`] instead of
/// probing the individual `Option` fields: the precedence between kinds is
/// then defined in exactly one place, and a future step kind extends this
/// enum — turning every dispatch site into a compile error instead of a
/// silent fall-through to provider dispatch.
#[derive(Debug, Clone, Copy)]
pub enum StepKind<'a> {
    /// Dispatch a synthetic action to an in-process provider.
    Provider,
    /// Invoke another chain by name and wait for it to complete.
    SubChain(&'a str),
    /// Fan out to concurrent sub-steps.
    Parallel(&'a ParallelStepGroup),
    /// Pause on a durable timer.
    Timer(&'a TimerStepConfig),
    /// Pause until an external signal is delivered.
    Signal(&'a SignalStepConfig),
    /// Execute on an external worker queue.
    Worker(&'a WorkerStepConfig),
    /// Emit a new action through the full gateway dispatch pipeline.
    Dispatch(&'a DispatchStepConfig),
}

impl StepKind<'_> {
    /// Stable lowercase label for this kind, matching the field names used
    /// in chain definitions (and in validation error messages).
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::Provider => "provider",
            Self::SubChain(_) => "sub_chain",
            Self::Parallel(_) => "parallel",
            Self::Timer(_) => "timer",
            Self::Signal(_) => "wait_for_signal",
            Self::Worker(_) => "worker",
            Self::Dispatch(_) => "dispatch",
        }
    }
}

/// What a paused chain execution is waiting on.
///
/// Set while the chain is in one of the waiting statuses
/// ([`ChainStatus::WaitingTimer`], [`ChainStatus::WaitingSignal`],
/// [`ChainStatus::WaitingWorker`]) and cleared when the wait resolves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WaitState {
    /// Retained provider work. Polling must preserve these attempt identities.
    Provider {
        step_index: usize,
        /// Logical chain attempt, preserved across every receipt poll.
        attempt: u32,
        pending: Vec<PendingProviderStep>,
        next_poll_at: DateTime<Utc>,
    },
    /// Waiting for a durable timer to fire.
    Timer {
        /// Index of the timer step.
        step_index: usize,
        /// When the timer fires.
        fire_at: DateTime<Utc>,
    },
    /// Waiting for an external signal.
    Signal {
        /// Index of the wait-for-signal step.
        step_index: usize,
        /// Name of the awaited signal.
        signal_name: String,
        /// When the wait times out, if a timeout is configured.
        timeout_at: Option<DateTime<Utc>>,
        /// Step to jump to on timeout, if configured.
        on_timeout: Option<String>,
    },
    /// Waiting for an external worker to complete a queued task.
    Worker {
        /// Index of the worker step.
        step_index: usize,
        /// ID of the enqueued worker task.
        task_id: String,
        /// Queue the task was enqueued on.
        queue: String,
        /// When the wait times out, if a timeout is configured.
        timeout_at: Option<DateTime<Utc>>,
    },
}

/// Observable pending work within a sequential or parallel provider step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingProviderStep {
    pub step_path: Vec<String>,
    pub provider: String,
    pub work: crate::ProviderWorkPending,
}

/// Comparison operator for branch conditions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BranchOperator {
    /// Equality check (`==`).
    Eq,
    /// Inequality check (`!=`).
    Neq,
    /// Check if a string field contains a substring.
    Contains,
    /// Check if a field exists and is not `null`.
    Exists,
    /// Greater than (`>`). Supports numeric and lexicographic string comparison.
    Gt,
    /// Less than (`<`). Supports numeric and lexicographic string comparison.
    Lt,
    /// Greater than or equal (`>=`). Supports numeric and lexicographic string comparison.
    Gte,
    /// Less than or equal (`<=`). Supports numeric and lexicographic string comparison.
    Lte,
}

/// A condition that determines which step to execute next after the current
/// step completes.
///
/// Conditions are evaluated in order; the first match wins.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BranchCondition {
    /// The field to evaluate. Supported paths:
    /// - `"success"` — boolean indicating step success/failure
    /// - `"body"` — the full response body
    /// - `"body.field.path"` — a nested field within the response body
    pub field: String,
    /// The comparison operator.
    pub operator: BranchOperator,
    /// The value to compare against. Ignored for the `exists` operator.
    #[serde(default)]
    pub value: Option<serde_json::Value>,
    /// The name of the target step to jump to when this condition matches.
    pub target: String,
}

impl BranchCondition {
    /// Create a new branch condition.
    #[must_use]
    pub fn new(
        field: impl Into<String>,
        operator: BranchOperator,
        value: Option<serde_json::Value>,
        target: impl Into<String>,
    ) -> Self {
        Self {
            field: field.into(),
            operator,
            value,
            target: target.into(),
        }
    }

    /// Evaluate this condition against a step result.
    ///
    /// Returns `true` if the condition matches.
    #[must_use]
    pub fn evaluate(&self, step_result: &StepResult) -> bool {
        let field_value = self.resolve_field(step_result);
        match self.operator {
            BranchOperator::Eq => self.value.as_ref().is_some_and(|v| field_value == *v),
            BranchOperator::Neq => self.value.as_ref().is_some_and(|v| field_value != *v),
            BranchOperator::Contains => {
                if let (
                    serde_json::Value::String(haystack),
                    Some(serde_json::Value::String(needle)),
                ) = (&field_value, self.value.as_ref())
                {
                    haystack.contains(needle.as_str())
                } else {
                    false
                }
            }
            BranchOperator::Exists => !field_value.is_null(),
            BranchOperator::Gt => self.compare_ordered(&field_value, std::cmp::Ordering::is_gt),
            BranchOperator::Lt => self.compare_ordered(&field_value, std::cmp::Ordering::is_lt),
            BranchOperator::Gte => self.compare_ordered(&field_value, std::cmp::Ordering::is_ge),
            BranchOperator::Lte => self.compare_ordered(&field_value, std::cmp::Ordering::is_le),
        }
    }

    /// Compare the resolved field value against `self.value` using an ordered
    /// comparison and return whether the given predicate holds.
    ///
    /// - For `Number` JSON values: compare as `f64` via `partial_cmp` (NaN yields `false`).
    /// - For `String` JSON values: lexicographic comparison.
    /// - Type mismatch or missing comparison value: `false`.
    fn compare_ordered(
        &self,
        field_value: &serde_json::Value,
        predicate: impl Fn(std::cmp::Ordering) -> bool,
    ) -> bool {
        let Some(cmp_value) = self.value.as_ref() else {
            return false;
        };

        match (field_value, cmp_value) {
            (serde_json::Value::Number(a), serde_json::Value::Number(b)) => {
                match (a.as_f64(), b.as_f64()) {
                    (Some(fa), Some(fb)) => fa.partial_cmp(&fb).is_some_and(&predicate),
                    _ => false,
                }
            }
            (serde_json::Value::String(a), serde_json::Value::String(b)) => predicate(a.cmp(b)),
            _ => false,
        }
    }

    /// Resolve the field path against a step result.
    fn resolve_field(&self, step_result: &StepResult) -> serde_json::Value {
        if self.field == "success" {
            return serde_json::Value::Bool(step_result.success);
        }

        if self.field == "body" {
            return step_result
                .response_body
                .clone()
                .unwrap_or(serde_json::Value::Null);
        }

        if let Some(path) = self.field.strip_prefix("body.") {
            let body = step_result
                .response_body
                .clone()
                .unwrap_or(serde_json::Value::Null);
            return resolve_json_path(&body, path);
        }

        serde_json::Value::Null
    }
}

/// Resolve a dotted path against a JSON value.
fn resolve_json_path(value: &serde_json::Value, path: &str) -> serde_json::Value {
    let mut current = value.clone();
    for segment in path.split('.') {
        match current {
            serde_json::Value::Object(ref map) => {
                current = map.get(segment).cloned().unwrap_or(serde_json::Value::Null);
            }
            _ => return serde_json::Value::Null,
        }
    }
    current
}
