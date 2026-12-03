use std::collections::{HashMap, HashSet, VecDeque};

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

/// Configuration for a single step in a task chain.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChainStepConfig {
    /// Name of this step (used for `{{steps.NAME.*}}` references).
    pub name: String,
    /// Provider to execute this step with.
    pub provider: String,
    /// Action type for the synthetic action.
    pub action_type: String,
    /// Template for the step payload. Supports `{{origin.*}}`, `{{prev.*}}`,
    /// `{{steps.NAME.*}}`, `{{chain_id}}`, `{{step_index}}`.
    pub payload_template: serde_json::Value,
    /// Optional per-step failure policy override.
    #[serde(default)]
    pub on_failure: Option<StepFailurePolicy>,
    /// Optional delay in seconds before executing this step.
    ///
    /// When set, the chain will wait this many seconds before the step becomes
    /// eligible for execution. The delay is relative to when the previous step
    /// completes.
    #[serde(default)]
    pub delay_seconds: Option<u64>,
    /// Optional list of branch conditions evaluated after this step completes.
    ///
    /// Conditions are evaluated in order; the first matching condition determines
    /// the next step. If no condition matches, `default_next` is used. If
    /// `default_next` is also `None`, the chain advances sequentially.
    #[serde(default)]
    pub branches: Vec<BranchCondition>,
    /// The default next step name when no branch condition matches.
    ///
    /// If `None` and no branch matches, the chain advances to the next
    /// sequential step.
    #[serde(default)]
    pub default_next: Option<String>,
    /// Optional sub-chain name to invoke instead of dispatching to a provider.
    ///
    /// When set, this step invokes another chain by name. The parent chain
    /// pauses at this step until the sub-chain completes, then resumes with
    /// the sub-chain's result. Mutually exclusive with `provider`.
    #[serde(default)]
    pub sub_chain: Option<String>,
    /// Optional parallel step group that fans out to multiple sub-steps
    /// concurrently. Mutually exclusive with `provider` and `sub_chain`.
    ///
    /// Boxed to keep `ChainStepConfig` small on the stack (avoids stack
    /// overflows in debug builds with deeply nested async state machines).
    #[serde(default)]
    pub parallel: Option<Box<ParallelStepGroup>>,
    /// Optional retry policy for this step. When set, a failed step is
    /// re-scheduled up to `max_retries` times with configurable backoff
    /// before the `on_failure` policy fires. Not supported on sub-chain
    /// or parallel parent steps.
    #[serde(default)]
    pub retry: Option<RetryPolicy>,
    /// Optional durable timer. The chain pauses at this step until the
    /// timer fires. Mutually exclusive with `provider`, `sub_chain`,
    /// `parallel`, `wait_for_signal`, and `worker`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timer: Option<TimerStepConfig>,
    /// Optional wait-for-signal configuration. The chain pauses at this
    /// step until the named signal is delivered. Mutually exclusive with
    /// the other step kinds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_for_signal: Option<SignalStepConfig>,
    /// Optional worker-queue configuration. The step is executed by an
    /// external worker polling the named queue instead of an in-process
    /// provider. Mutually exclusive with the other step kinds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<WorkerStepConfig>,
    /// Optional full-pipeline action dispatch. Mutually exclusive with every
    /// other step kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch: Option<DispatchStepConfig>,
}

impl ChainStepConfig {
    /// Create a new step configuration.
    #[must_use]
    pub fn new(
        name: impl Into<String>,
        provider: impl Into<String>,
        action_type: impl Into<String>,
        payload_template: serde_json::Value,
    ) -> Self {
        Self {
            name: name.into(),
            provider: provider.into(),
            action_type: action_type.into(),
            payload_template,
            on_failure: None,
            delay_seconds: None,
            branches: Vec::new(),
            default_next: None,
            sub_chain: None,
            parallel: None,
            retry: None,
            timer: None,
            wait_for_signal: None,
            worker: None,
            dispatch: None,
        }
    }

    /// Create a new sub-chain step that invokes another chain by name.
    #[must_use]
    pub fn new_sub_chain(name: impl Into<String>, sub_chain_name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            provider: String::new(),
            action_type: String::new(),
            payload_template: serde_json::Value::Object(serde_json::Map::new()),
            on_failure: None,
            delay_seconds: None,
            branches: Vec::new(),
            default_next: None,
            sub_chain: Some(sub_chain_name.into()),
            parallel: None,
            retry: None,
            timer: None,
            wait_for_signal: None,
            worker: None,
            dispatch: None,
        }
    }

    /// Create a new parallel step that fans out to multiple sub-steps.
    #[must_use]
    pub fn new_parallel(name: impl Into<String>, group: ParallelStepGroup) -> Self {
        Self {
            name: name.into(),
            provider: String::new(),
            action_type: String::new(),
            payload_template: serde_json::Value::Object(serde_json::Map::new()),
            on_failure: None,
            delay_seconds: None,
            branches: Vec::new(),
            default_next: None,
            sub_chain: None,
            parallel: Some(Box::new(group)),
            retry: None,
            timer: None,
            wait_for_signal: None,
            worker: None,
            dispatch: None,
        }
    }

    /// Create a new durable timer step.
    #[must_use]
    pub fn new_timer(name: impl Into<String>, timer: TimerStepConfig) -> Self {
        let mut step = Self::new(
            name,
            "",
            "",
            serde_json::Value::Object(serde_json::Map::new()),
        );
        step.timer = Some(timer);
        step
    }

    /// Create a new wait-for-signal step.
    #[must_use]
    pub fn new_wait_for_signal(name: impl Into<String>, signal: SignalStepConfig) -> Self {
        let mut step = Self::new(
            name,
            "",
            "",
            serde_json::Value::Object(serde_json::Map::new()),
        );
        step.wait_for_signal = Some(signal);
        step
    }

    /// Create a new worker-queue step. The `payload_template` is resolved and
    /// delivered to the worker as the task payload.
    #[must_use]
    pub fn new_worker(
        name: impl Into<String>,
        worker: WorkerStepConfig,
        payload_template: serde_json::Value,
    ) -> Self {
        let mut step = Self::new(name, "", "", payload_template);
        step.worker = Some(worker);
        step
    }

    /// Create a step that emits a new action through the full gateway pipeline.
    #[must_use]
    pub fn new_dispatch(
        name: impl Into<String>,
        dispatch: DispatchStepConfig,
        payload_template: serde_json::Value,
    ) -> Self {
        let mut step = Self::new(name, "", "", payload_template);
        step.dispatch = Some(dispatch);
        step
    }

    /// The canonical kind of this step, for engine dispatch.
    ///
    /// A valid step sets at most one kind ([`ChainConfig::validate`] rejects
    /// combinations). For defense in depth against an invalid config that
    /// slipped past validation, the precedence here mirrors the engine's
    /// historical dispatch order: timer, wait-for-signal, worker, dispatch,
    /// sub-chain, parallel, then provider.
    #[must_use]
    pub fn kind(&self) -> StepKind<'_> {
        if let Some(ref timer) = self.timer {
            StepKind::Timer(timer)
        } else if let Some(ref signal) = self.wait_for_signal {
            StepKind::Signal(signal)
        } else if let Some(ref worker) = self.worker {
            StepKind::Worker(worker)
        } else if let Some(ref dispatch) = self.dispatch {
            StepKind::Dispatch(dispatch)
        } else if let Some(ref sub_chain) = self.sub_chain {
            StepKind::SubChain(sub_chain)
        } else if let Some(ref parallel) = self.parallel {
            StepKind::Parallel(parallel)
        } else {
            StepKind::Provider
        }
    }

    /// Returns `true` if this step invokes a sub-chain.
    ///
    /// Note: the `is_*` helpers probe the individual fields (so
    /// [`ChainConfig::validate`] can detect steps that illegally set several
    /// kinds); dispatch code should match on [`Self::kind`] instead.
    #[must_use]
    pub fn is_sub_chain(&self) -> bool {
        self.sub_chain.is_some()
    }

    /// Returns `true` if this step is a parallel fan-out group.
    #[must_use]
    pub fn is_parallel(&self) -> bool {
        self.parallel.is_some()
    }

    /// Returns `true` if this step is a durable timer.
    #[must_use]
    pub fn is_timer(&self) -> bool {
        self.timer.is_some()
    }

    /// Returns `true` if this step waits for an external signal.
    #[must_use]
    pub fn is_wait_for_signal(&self) -> bool {
        self.wait_for_signal.is_some()
    }

    /// Returns `true` if this step is executed by an external worker queue.
    #[must_use]
    pub fn is_worker(&self) -> bool {
        self.worker.is_some()
    }

    /// Returns `true` if this step emits an action through the gateway.
    #[must_use]
    pub fn is_dispatch(&self) -> bool {
        self.dispatch.is_some()
    }

    /// Set the parallel step group.
    #[must_use]
    pub fn with_parallel(mut self, group: ParallelStepGroup) -> Self {
        self.parallel = Some(Box::new(group));
        self
    }

    /// Set the per-step failure policy.
    #[must_use]
    pub fn with_on_failure(mut self, policy: StepFailurePolicy) -> Self {
        self.on_failure = Some(policy);
        self
    }

    /// Set a delay (in seconds) before this step becomes eligible for execution.
    #[must_use]
    pub fn with_delay(mut self, seconds: u64) -> Self {
        self.delay_seconds = Some(seconds);
        self
    }

    /// Add a branch condition to this step.
    #[must_use]
    pub fn with_branch(mut self, condition: BranchCondition) -> Self {
        self.branches.push(condition);
        self
    }

    /// Set the default next step when no branch condition matches.
    #[must_use]
    pub fn with_default_next(mut self, step_name: impl Into<String>) -> Self {
        self.default_next = Some(step_name.into());
        self
    }

    /// Set a retry policy for this step.
    #[must_use]
    pub fn with_retry(mut self, policy: RetryPolicy) -> Self {
        self.retry = Some(policy);
        self
    }

    /// Returns `true` if this step has any branching configuration.
    #[must_use]
    pub fn has_branches(&self) -> bool {
        !self.branches.is_empty() || self.default_next.is_some()
    }
}

/// Target for outbound notifications dispatched when a chain is cancelled.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChainNotificationTarget {
    /// Provider to dispatch the notification through.
    pub provider: String,
    /// Action type for the notification action.
    pub action_type: String,
}

/// Durable progress for a cancellation notification.
///
/// This is part of the terminal chain record so a successful cancellation
/// cannot lose its outbound notification between independent writes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChainCancellationHandoff {
    /// Stable action ID for downstream idempotency across retries.
    pub delivery_id: String,
    /// Provider recorded from the execution's pinned definition.
    pub provider: String,
    /// Action type recorded from the execution's pinned definition.
    pub action_type: String,
    /// Claim token for one retrying gateway instance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_token: Option<String>,
    /// Claim expiry; a later cleanup sweep may reclaim it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_expires_at: Option<DateTime<Utc>>,
    /// Set only after a claimant durably records delivery acknowledgement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<DateTime<Utc>>,
}

/// Configuration for a task chain — a sequence of steps executed in order.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChainConfig {
    /// Unique name for this chain (referenced from rules).
    pub name: String,
    /// Definition version, starting at 1 and bumped on every update.
    ///
    /// In-flight executions pin the definition (and version) they started
    /// with, so updating a chain never changes the behavior of executions
    /// that are already running.
    #[serde(default = "default_chain_version")]
    pub version: u64,
    /// Ordered list of steps to execute.
    pub steps: Vec<ChainStepConfig>,
    /// Chain-level failure policy.
    #[serde(default)]
    pub on_failure: ChainFailurePolicy,
    /// Optional timeout in seconds for the entire chain.
    pub timeout_seconds: Option<u64>,
    /// Optional notification target dispatched when the chain is cancelled.
    #[serde(default)]
    pub on_cancel: Option<ChainNotificationTarget>,
}

fn default_chain_version() -> u64 {
    1
}

impl ChainConfig {
    /// Create a new chain configuration with the given name.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            version: default_chain_version(),
            steps: Vec::new(),
            on_failure: ChainFailurePolicy::default(),
            timeout_seconds: None,
            on_cancel: None,
        }
    }

    /// Add a step to the chain.
    #[must_use]
    pub fn with_step(mut self, step: ChainStepConfig) -> Self {
        self.steps.push(step);
        self
    }

    /// Set the chain-level failure policy.
    #[must_use]
    pub fn with_on_failure(mut self, policy: ChainFailurePolicy) -> Self {
        self.on_failure = policy;
        self
    }

    /// Set the chain timeout in seconds.
    #[must_use]
    pub fn with_timeout(mut self, seconds: u64) -> Self {
        self.timeout_seconds = Some(seconds);
        self
    }

    /// Set the notification target dispatched when the chain is cancelled.
    #[must_use]
    pub fn with_on_cancel(mut self, target: ChainNotificationTarget) -> Self {
        self.on_cancel = Some(target);
        self
    }

    /// Build a map from step name to step index for quick lookups.
    #[must_use]
    pub fn step_index_map(&self) -> HashMap<String, usize> {
        self.steps
            .iter()
            .enumerate()
            .map(|(i, s)| (s.name.clone(), i))
            .collect()
    }

    /// Returns `true` if any step in this chain uses branching.
    #[must_use]
    pub fn has_branches(&self) -> bool {
        self.steps.iter().any(ChainStepConfig::has_branches)
    }

    /// Validate the chain configuration, checking for:
    /// - Duplicate step names
    /// - Branch targets referencing non-existent steps
    /// - Cycles in the branch graph (a step must not be reachable from itself)
    ///
    /// Returns a list of validation error messages. An empty list means valid.
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn validate(&self) -> Vec<String> {
        let mut errors = Vec::new();
        let step_names: HashSet<&str> = self.steps.iter().map(|s| s.name.as_str()).collect();

        // Check for duplicate step names.
        if step_names.len() != self.steps.len() {
            let mut seen = HashSet::new();
            for step in &self.steps {
                if !seen.insert(&step.name) {
                    errors.push(format!("duplicate step name: `{}`", step.name));
                }
            }
        }

        // Check that sub-chain steps don't also specify a provider.
        for step in &self.steps {
            if step.sub_chain.is_some() && !step.provider.is_empty() {
                errors.push(format!(
                    "step `{}` has both `sub_chain` and `provider` set; they are mutually exclusive",
                    step.name
                ));
            }
        }

        // Check mutual exclusivity and validity of parallel steps.
        for step in &self.steps {
            if let Some(ref group) = step.parallel {
                if !step.provider.is_empty() {
                    errors.push(format!(
                        "step `{}` has both `parallel` and `provider` set; they are mutually exclusive",
                        step.name
                    ));
                }
                if step.sub_chain.is_some() {
                    errors.push(format!(
                        "step `{}` has both `parallel` and `sub_chain` set; they are mutually exclusive",
                        step.name
                    ));
                }
                if group.steps.is_empty() {
                    errors.push(format!(
                        "parallel step `{}` must have at least one sub-step",
                        step.name
                    ));
                }
                let mut sub_step_names = HashSet::new();
                for sub_step in &group.steps {
                    // Reject nested parallel.
                    if sub_step.parallel.is_some() {
                        errors.push(format!(
                            "nested parallel not allowed: sub-step `{}` in parallel step `{}`",
                            sub_step.name, step.name
                        ));
                    }
                    // Reject sub-chains inside parallel groups.
                    if sub_step.sub_chain.is_some() {
                        errors.push(format!(
                            "sub-chains not allowed inside parallel groups: sub-step `{}` in parallel step `{}`",
                            sub_step.name, step.name
                        ));
                    }
                    if sub_step.dispatch.is_some() {
                        errors.push(format!(
                            "dispatch steps not allowed inside parallel groups: sub-step `{}` in parallel step `{}`",
                            sub_step.name, step.name
                        ));
                    }
                    // Reject branches on individual sub-steps.
                    if sub_step.has_branches() {
                        errors.push(format!(
                            "branches not allowed on parallel sub-steps: sub-step `{}` in parallel step `{}`",
                            sub_step.name, step.name
                        ));
                    }
                    // Check for duplicate sub-step names within the group.
                    if !sub_step_names.insert(&sub_step.name) {
                        errors.push(format!(
                            "duplicate sub-step name `{}` in parallel step `{}`",
                            sub_step.name, step.name
                        ));
                    }
                    // Check that sub-step names don't conflict with top-level step names.
                    if step_names.contains(sub_step.name.as_str()) {
                        errors.push(format!(
                            "parallel sub-step `{}` conflicts with top-level step name in chain",
                            sub_step.name
                        ));
                    }
                }
                // Validate max_concurrency.
                if let Some(max) = group.max_concurrency
                    && max == 0
                {
                    errors.push(format!(
                        "parallel step `{}`: `max_concurrency` must be >= 1",
                        step.name
                    ));
                }
            }
        }

        // Validate special steps: mutual exclusivity with
        // every other step kind, and internal consistency.
        for step in &self.steps {
            let kinds = [
                (!step.provider.is_empty(), "provider"),
                (step.is_sub_chain(), "sub_chain"),
                (step.is_parallel(), "parallel"),
                (step.is_timer(), "timer"),
                (step.is_wait_for_signal(), "wait_for_signal"),
                (step.is_worker(), "worker"),
                (step.is_dispatch(), "dispatch"),
            ];
            let set: Vec<&str> = kinds
                .iter()
                .filter_map(|(on, name)| on.then_some(*name))
                .collect();
            // Pairs among provider/sub_chain/parallel are reported by the
            // dedicated checks above; flag combinations involving newer
            // special step kinds here.
            if set.len() > 1
                && set
                    .iter()
                    .any(|k| matches!(*k, "timer" | "wait_for_signal" | "worker" | "dispatch"))
            {
                errors.push(format!(
                    "step `{}` sets multiple step kinds ({}); they are mutually exclusive",
                    step.name,
                    set.join(", ")
                ));
            }
            if let Some(ref timer) = step.timer {
                match (timer.duration_seconds, timer.until) {
                    (Some(_), Some(_)) | (None, None) => errors.push(format!(
                        "timer step `{}` must set exactly one of `duration_seconds` or `until`",
                        step.name
                    )),
                    (Some(0), None) => errors.push(format!(
                        "timer step `{}`: `duration_seconds` must be >= 1",
                        step.name
                    )),
                    _ => {}
                }
            }
            if let Some(ref signal) = step.wait_for_signal {
                if signal.signal_name.is_empty() {
                    errors.push(format!(
                        "wait_for_signal step `{}` must set a non-empty `signal_name`",
                        step.name
                    ));
                }
                if signal.on_timeout.is_some() && signal.timeout_seconds.is_none() {
                    errors.push(format!(
                        "wait_for_signal step `{}` sets `on_timeout` without `timeout_seconds`",
                        step.name
                    ));
                }
                if let Some(ref target) = signal.on_timeout
                    && !step_names.contains(target.as_str())
                {
                    errors.push(format!(
                        "wait_for_signal step `{}` has on_timeout targeting non-existent step `{target}`",
                        step.name
                    ));
                }
            }
            if let Some(ref worker) = step.worker {
                if worker.queue.is_empty() {
                    errors.push(format!(
                        "worker step `{}` must set a non-empty `queue`",
                        step.name
                    ));
                } else if !worker
                    .queue
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                {
                    // ':' is the state-store key delimiter; allowing it
                    // would cross-contaminate per-queue prefix scans.
                    errors.push(format!(
                        "worker step `{}`: queue name `{}` may only contain [A-Za-z0-9._-]",
                        step.name, worker.queue
                    ));
                }
                if worker.max_attempts == Some(0) {
                    errors.push(format!(
                        "worker step `{}`: `max_attempts` must be >= 1",
                        step.name
                    ));
                }
            }
            if let Some(ref dispatch) = step.dispatch {
                if dispatch.provider.trim().is_empty() {
                    errors.push(format!(
                        "dispatch step `{}` must set a non-empty `provider`",
                        step.name
                    ));
                }
                if dispatch.action_type.trim().is_empty() {
                    errors.push(format!(
                        "dispatch step `{}` must set a non-empty `action_type`",
                        step.name
                    ));
                }
                if dispatch
                    .dedup_key
                    .as_ref()
                    .is_some_and(|key| key.trim().is_empty())
                {
                    errors.push(format!(
                        "dispatch step `{}` must not set an empty `dedup_key`",
                        step.name
                    ));
                }
            }
        }

        // Retry is only meaningful where the engine re-executes the work
        // itself: provider, worker, and full-pipeline dispatch steps.
        for step in &self.steps {
            if step.retry.is_none() {
                continue;
            }
            match step.kind() {
                StepKind::Timer(_) | StepKind::Signal(_) => errors.push(format!(
                    "step `{}` has a retry policy on a timer/wait_for_signal step; retry is only supported on provider and worker steps",
                    step.name
                )),
                StepKind::SubChain(_) => errors.push(format!(
                    "step `{}` has a retry policy on a sub-chain step; retry is only supported on provider steps",
                    step.name
                )),
                StepKind::Parallel(_) => errors.push(format!(
                    "step `{}` has a retry policy on a parallel step; retry is only supported on provider steps",
                    step.name
                )),
                StepKind::Provider | StepKind::Worker(_) | StepKind::Dispatch(_) => {}
            }
        }

        // Check that all branch targets reference existing steps.
        for step in &self.steps {
            for branch in &step.branches {
                if !step_names.contains(branch.target.as_str()) {
                    errors.push(format!(
                        "step `{}` branches to non-existent step `{}`",
                        step.name, branch.target
                    ));
                }
            }
            if let Some(ref default_next) = step.default_next
                && !step_names.contains(default_next.as_str())
            {
                errors.push(format!(
                    "step `{}` has default_next targeting non-existent step `{default_next}`",
                    step.name
                ));
            }
        }

        // Check for cycles using BFS from each step.
        let index_map = self.step_index_map();
        for (i, step) in self.steps.iter().enumerate() {
            if !step.has_branches() {
                continue;
            }
            // Collect all possible next steps from this step (via branches).
            let mut visited = HashSet::new();
            let mut queue = VecDeque::new();
            for branch in &step.branches {
                if let Some(&target_idx) = index_map.get(&branch.target) {
                    queue.push_back(target_idx);
                }
            }
            if let Some(ref default_next) = step.default_next
                && let Some(&target_idx) = index_map.get(default_next)
            {
                queue.push_back(target_idx);
            }
            while let Some(idx) = queue.pop_front() {
                if idx == i {
                    errors.push(format!(
                        "cycle detected: step `{}` is reachable from itself via branches",
                        step.name
                    ));
                    break;
                }
                if !visited.insert(idx) {
                    continue;
                }
                if idx < self.steps.len() {
                    let target_step = &self.steps[idx];
                    for branch in &target_step.branches {
                        if let Some(&next_idx) = index_map.get(&branch.target) {
                            queue.push_back(next_idx);
                        }
                    }
                    if let Some(ref dn) = target_step.default_next
                        && let Some(&next_idx) = index_map.get(dn)
                    {
                        queue.push_back(next_idx);
                    }
                    // Also consider sequential fallthrough for steps without branches.
                    if !target_step.has_branches() && idx + 1 < self.steps.len() {
                        queue.push_back(idx + 1);
                    }
                }
            }
        }

        errors
    }
}

/// Status of a chain execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChainStatus {
    /// Chain is currently executing steps.
    Running,
    /// All steps completed successfully.
    Completed,
    /// A step failed and the chain was aborted.
    Failed,
    /// The chain was explicitly cancelled.
    Cancelled,
    /// The chain exceeded its timeout.
    TimedOut,
    /// Chain is waiting for a sub-chain to complete.
    WaitingSubChain,
    /// Chain is executing a parallel step group.
    WaitingParallel,
    /// Chain is paused on a durable timer.
    WaitingTimer,
    /// Chain is paused waiting for an external signal.
    WaitingSignal,
    /// Chain is paused waiting for an external worker to complete a task.
    WaitingWorker,
    /// A provider attempt is in flight or requires durable reconciliation.
    WaitingProvider,
}

impl ChainStatus {
    /// Returns `true` for statuses where the chain is still in progress
    /// (running or paused on a wait), i.e. not in a terminal state.
    #[must_use]
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Running
                | Self::WaitingSubChain
                | Self::WaitingParallel
                | Self::WaitingTimer
                | Self::WaitingSignal
                | Self::WaitingWorker
                | Self::WaitingProvider
        )
    }
}

/// Result of a single chain step execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepResult {
    /// Name of the step.
    pub step_name: String,
    /// Whether the step completed successfully.
    pub success: bool,
    /// Response body from the provider (if successful).
    pub response_body: Option<serde_json::Value>,
    /// Error message (if failed).
    pub error: Option<String>,
    /// When this step completed.
    pub completed_at: DateTime<Utc>,
    /// Which attempt produced this result (1-based). `None` for chains
    /// created before retry support was added.
    #[serde(default)]
    pub attempt: Option<u32>,
    /// When this attempt started executing.
    #[serde(default)]
    pub started_at: Option<DateTime<Utc>>,
}

impl StepResult {
    /// Create a new step result without retry metadata.
    #[must_use]
    pub fn new(
        step_name: impl Into<String>,
        success: bool,
        response_body: Option<serde_json::Value>,
        error: Option<String>,
        completed_at: DateTime<Utc>,
    ) -> Self {
        Self {
            step_name: step_name.into(),
            success,
            response_body,
            error,
            completed_at,
            attempt: None,
            started_at: None,
        }
    }

    /// Create a new step result with retry metadata.
    #[must_use]
    pub fn with_attempt(mut self, attempt: u32, started_at: DateTime<Utc>) -> Self {
        self.attempt = Some(attempt);
        self.started_at = Some(started_at);
        self
    }
}

/// Runtime state of a chain execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChainState {
    /// Store revision used to fence updates after an execution lock expires.
    /// Runtime-only; absent from stored JSON and HTTP responses.
    #[serde(skip)]
    pub state_version: Option<u64>,
    /// Internal history-retention handoff. Absent on legacy executions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_retention: Option<crate::execution_history::HistoryRetention>,
    /// Unique identifier for this chain execution.
    pub chain_id: String,
    /// Name of the chain configuration.
    pub chain_name: String,
    /// The original action that triggered the chain.
    pub origin_action: crate::Action,
    /// Index of the current step being executed (0-based).
    pub current_step: usize,
    /// Total number of steps in the chain.
    pub total_steps: usize,
    /// Current execution status.
    pub status: ChainStatus,
    /// Exact terminal outcome selected with the terminal state transition.
    /// This preserves distinctions such as a definition change when terminal
    /// side effects must be recovered after a process interruption.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_outcome: Option<String>,
    /// Results for each completed step (indexed by step position).
    pub step_results: Vec<Option<StepResult>>,
    /// When the chain execution started.
    pub started_at: DateTime<Utc>,
    /// When the chain state was last updated.
    pub updated_at: DateTime<Utc>,
    /// When the chain will time out (if a timeout is configured).
    pub expires_at: Option<DateTime<Utc>>,
    /// Namespace of the originating action.
    pub namespace: String,
    /// Tenant of the originating action.
    pub tenant: String,
    /// Reason for cancellation (if cancelled).
    #[serde(default)]
    pub cancel_reason: Option<String>,
    /// Who cancelled the chain (if cancelled).
    #[serde(default)]
    pub cancelled_by: Option<String>,
    /// Durable cancellation-notification delivery progress. Missing on chains
    /// written before notification recovery was introduced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancellation_handoff: Option<ChainCancellationHandoff>,
    /// Ordered list of step names that have been executed (or are being
    /// executed), representing the actual execution path through the chain.
    /// For linear chains this matches the step order; for branching chains
    /// it records the branch path taken.
    #[serde(default)]
    pub execution_path: Vec<String>,
    /// If this chain was spawned as a sub-chain, the parent chain's ID.
    #[serde(default)]
    pub parent_chain_id: Option<String>,
    /// If this chain was spawned as a sub-chain, the step index in the parent
    /// chain that triggered it.
    #[serde(default)]
    pub parent_step_index: Option<usize>,
    /// IDs of child chains spawned by sub-chain steps in this chain.
    #[serde(default)]
    pub child_chain_ids: Vec<String>,
    /// If this chain backs an A2A Task, the task's id. Set together
    /// with `Task.chain_id` by the A2A↔Chain bridge so the chain
    /// engine's `advance_chain` / `cancel_chain` hooks can project
    /// chain status onto the linked Task without a reverse index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// Runtime state of a currently-executing parallel step group.
    #[serde(default)]
    pub parallel_state: Option<ParallelExecutionState>,
    /// Results from sub-steps within a parallel group, keyed by sub-step name.
    /// Accessible via `{{steps.SUB_STEP_NAME.body.*}}` templates.
    #[serde(default)]
    pub parallel_sub_results: HashMap<String, StepResult>,
    /// Current attempt number for each step (1-based, indexed parallel to
    /// `step_results`). Defaults to zeros for chains created before retry
    /// support was added.
    #[serde(default)]
    pub step_attempts: Vec<u32>,
    /// Full execution history per step: all attempts including retries.
    /// Outer `Vec` is indexed by step position, inner `Vec` is ordered by
    /// attempt number.
    #[serde(default)]
    pub step_history: Vec<Vec<StepAttempt>>,
    /// Identity of the caller that initiated the chain. Propagated to every
    /// step, terminal, and pre-execution intent audit record so compliance
    /// trails attribute the originating principal (chain audit records
    /// previously left `caller_id`/`auth_method` empty). `None` for chains
    /// started without an authenticated caller, and for sub-chains it is
    /// inherited from the parent.
    #[serde(default)]
    pub caller: Option<Caller>,
    /// Version of the chain definition this execution pinned at start.
    #[serde(default = "default_chain_version")]
    pub chain_version: u64,
    /// Legacy: a full snapshot of the chain definition embedded in the
    /// execution. New executions leave this `None` and resolve their pinned
    /// definition from the shared `chain_def_pinned` store by
    /// `(chain_name, chain_version)` instead — embedding the definition
    /// multiplied every chain-state persist by its size. Still honored on
    /// read for executions persisted by older builds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_snapshot: Option<Box<ChainConfig>>,
    /// Durable dispatch receipt storage ID. Admitted chains retain their state
    /// without automatic TTL so interrupted receipt completion cannot recreate
    /// an execution after its terminal state expires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch_receipt_id: Option<String>,
    /// User-defined, queryable key-value attributes for visibility
    /// (`GET /v1/executions?attr=key=value`). Seeded from the origin
    /// action's metadata labels and updatable via
    /// `PUT /v1/executions/{id}/attributes`.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub search_attributes: HashMap<String, serde_json::Value>,
    /// What the execution is currently waiting on, when paused in a
    /// waiting status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_state: Option<WaitState>,
}

/// DFS coloring for cycle detection.
#[derive(Clone, Copy, PartialEq)]
enum DfsColor {
    White,
    Gray,
    Black,
}

/// DFS cycle detection helper for `validate_chain_graph`.
fn chain_graph_dfs<'a>(
    node: &'a str,
    adjacency: &HashMap<&str, Vec<&'a str>>,
    colors: &mut HashMap<&'a str, DfsColor>,
    path: &mut Vec<&'a str>,
    errors: &mut Vec<String>,
) {
    colors.insert(node, DfsColor::Gray);
    path.push(node);

    if let Some(neighbors) = adjacency.get(node) {
        for &neighbor in neighbors {
            match colors.get(neighbor) {
                Some(DfsColor::Gray) => {
                    // Found a cycle — build the cycle path for the error message.
                    let cycle_start = path.iter().position(|&n| n == neighbor).unwrap();
                    let cycle: Vec<&str> = path[cycle_start..].to_vec();
                    errors.push(format!(
                        "sub-chain cycle detected: {} -> {neighbor}",
                        cycle.join(" -> ")
                    ));
                }
                Some(DfsColor::White) => {
                    chain_graph_dfs(neighbor, adjacency, colors, path, errors);
                }
                _ => {} // Black — already fully explored
            }
        }
    }

    path.pop();
    colors.insert(node, DfsColor::Black);
}

/// Validate the sub-chain reference graph across all chain configurations.
///
/// Checks that:
/// - All `sub_chain` references point to known chain names
/// - There are no cycles in the sub-chain graph (A -> B -> C -> A)
///
/// Returns a list of validation error messages. An empty list means valid.
#[must_use]
pub fn validate_chain_graph<S: std::hash::BuildHasher>(
    chains: &HashMap<String, ChainConfig, S>,
) -> Vec<String> {
    let mut errors = Vec::new();

    // Build adjacency: chain_name -> set of sub-chain names it references.
    let mut adjacency: HashMap<&str, Vec<&str>> = HashMap::new();
    for (name, config) in chains {
        let refs: Vec<&str> = config
            .steps
            .iter()
            .filter_map(|s| s.sub_chain.as_deref())
            .collect();

        // Check that all sub-chain references point to known chains.
        for sub in &refs {
            if !chains.contains_key(*sub) {
                errors.push(format!(
                    "chain `{name}` references unknown sub-chain `{sub}`"
                ));
            }
        }

        adjacency.insert(name.as_str(), refs);
    }

    let mut colors: HashMap<&str, DfsColor> = chains
        .keys()
        .map(|k| (k.as_str(), DfsColor::White))
        .collect();

    for &node in colors.clone().keys() {
        if colors[node] == DfsColor::White {
            let mut path = Vec::new();
            chain_graph_dfs(node, &adjacency, &mut colors, &mut path, &mut errors);
        }
    }

    errors
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chain_config_builder() {
        let config = ChainConfig::new("my-chain")
            .with_step(ChainStepConfig::new(
                "step1",
                "provider-a",
                "do_thing",
                serde_json::json!({"key": "value"}),
            ))
            .with_step(
                ChainStepConfig::new("step2", "provider-b", "do_other", serde_json::json!({}))
                    .with_on_failure(StepFailurePolicy::Skip),
            )
            .with_on_failure(ChainFailurePolicy::AbortNoDlq)
            .with_timeout(300);

        assert_eq!(config.name, "my-chain");
        assert_eq!(config.steps.len(), 2);
        assert_eq!(config.steps[0].name, "step1");
        assert_eq!(config.steps[1].on_failure, Some(StepFailurePolicy::Skip));
        assert_eq!(config.on_failure, ChainFailurePolicy::AbortNoDlq);
        assert_eq!(config.timeout_seconds, Some(300));
    }

    #[test]
    fn default_failure_policy_is_abort() {
        assert_eq!(ChainFailurePolicy::default(), ChainFailurePolicy::Abort);
    }

    #[test]
    fn chain_config_serde_roundtrip() {
        let config = ChainConfig::new("test-chain")
            .with_step(ChainStepConfig::new(
                "search",
                "search-api",
                "web_search",
                serde_json::json!({"query": "{{origin.payload.query}}"}),
            ))
            .with_timeout(120);

        let json = serde_json::to_string(&config).unwrap();
        let back: ChainConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.name, "test-chain");
        assert_eq!(back.steps.len(), 1);
        assert_eq!(back.timeout_seconds, Some(120));
    }

    #[test]
    fn chain_status_serde_roundtrip() {
        let statuses = vec![
            ChainStatus::Running,
            ChainStatus::Completed,
            ChainStatus::Failed,
            ChainStatus::Cancelled,
            ChainStatus::TimedOut,
            ChainStatus::WaitingSubChain,
            ChainStatus::WaitingParallel,
        ];
        for status in &statuses {
            let json = serde_json::to_string(status).unwrap();
            let back: ChainStatus = serde_json::from_str(&json).unwrap();
            assert_eq!(&back, status);
        }
    }

    #[test]
    fn chain_failure_policy_serde_roundtrip() {
        let policies = vec![ChainFailurePolicy::Abort, ChainFailurePolicy::AbortNoDlq];
        for policy in &policies {
            let json = serde_json::to_string(policy).unwrap();
            let back: ChainFailurePolicy = serde_json::from_str(&json).unwrap();
            assert_eq!(&back, policy);
        }
    }

    #[test]
    fn step_failure_policy_serde_roundtrip() {
        let policies = vec![
            StepFailurePolicy::Abort,
            StepFailurePolicy::Skip,
            StepFailurePolicy::Dlq,
        ];
        for policy in &policies {
            let json = serde_json::to_string(policy).unwrap();
            let back: StepFailurePolicy = serde_json::from_str(&json).unwrap();
            assert_eq!(&back, policy);
        }
    }

    #[test]
    fn branch_condition_evaluate_success_eq() {
        let cond = BranchCondition::new(
            "success",
            BranchOperator::Eq,
            Some(serde_json::Value::Bool(true)),
            "next-step",
        );
        let result = StepResult {
            step_name: "check".into(),
            success: true,
            response_body: None,
            error: None,
            completed_at: Utc::now(),
            attempt: None,
            started_at: None,
        };
        assert!(cond.evaluate(&result));
    }

    #[test]
    fn branch_condition_evaluate_body_field() {
        let cond = BranchCondition::new(
            "body.status",
            BranchOperator::Eq,
            Some(serde_json::json!("critical")),
            "escalate",
        );
        let result = StepResult {
            step_name: "check".into(),
            success: true,
            response_body: Some(serde_json::json!({"status": "critical", "count": 5})),
            error: None,
            completed_at: Utc::now(),
            attempt: None,
            started_at: None,
        };
        assert!(cond.evaluate(&result));
    }

    #[test]
    fn branch_condition_evaluate_neq() {
        let cond = BranchCondition::new(
            "body.level",
            BranchOperator::Neq,
            Some(serde_json::json!("info")),
            "alert",
        );
        let result = StepResult {
            step_name: "check".into(),
            success: true,
            response_body: Some(serde_json::json!({"level": "error"})),
            error: None,
            completed_at: Utc::now(),
            attempt: None,
            started_at: None,
        };
        assert!(cond.evaluate(&result));
    }

    #[test]
    fn branch_condition_evaluate_contains() {
        let cond = BranchCondition::new(
            "body.message",
            BranchOperator::Contains,
            Some(serde_json::json!("timeout")),
            "retry",
        );
        let result = StepResult {
            step_name: "call".into(),
            success: false,
            response_body: Some(serde_json::json!({"message": "connection timeout after 30s"})),
            error: None,
            completed_at: Utc::now(),
            attempt: None,
            started_at: None,
        };
        assert!(cond.evaluate(&result));
    }

    #[test]
    fn branch_condition_evaluate_exists() {
        let cond = BranchCondition::new("body.data", BranchOperator::Exists, None, "process");
        let result = StepResult {
            step_name: "fetch".into(),
            success: true,
            response_body: Some(serde_json::json!({"data": [1, 2, 3]})),
            error: None,
            completed_at: Utc::now(),
            attempt: None,
            started_at: None,
        };
        assert!(cond.evaluate(&result));

        let result_no_data = StepResult {
            step_name: "fetch".into(),
            success: true,
            response_body: Some(serde_json::json!({"other": true})),
            error: None,
            completed_at: Utc::now(),
            attempt: None,
            started_at: None,
        };
        assert!(!cond.evaluate(&result_no_data));
    }

    #[test]
    fn branch_condition_missing_field_returns_null() {
        let cond = BranchCondition::new(
            "body.nonexistent.deep",
            BranchOperator::Eq,
            Some(serde_json::json!("x")),
            "step",
        );
        let result = StepResult {
            step_name: "s".into(),
            success: true,
            response_body: Some(serde_json::json!({"other": 1})),
            error: None,
            completed_at: Utc::now(),
            attempt: None,
            started_at: None,
        };
        assert!(!cond.evaluate(&result));
    }

    #[test]
    fn chain_step_config_with_branches() {
        let step = ChainStepConfig::new("check", "api", "get_status", serde_json::json!({}))
            .with_branch(BranchCondition::new(
                "body.severity",
                BranchOperator::Eq,
                Some(serde_json::json!("high")),
                "escalate",
            ))
            .with_branch(BranchCondition::new(
                "body.severity",
                BranchOperator::Eq,
                Some(serde_json::json!("low")),
                "log-only",
            ))
            .with_default_next("notify");

        assert!(step.has_branches());
        assert_eq!(step.branches.len(), 2);
        assert_eq!(step.default_next.as_deref(), Some("notify"));
    }

    #[test]
    fn chain_step_config_without_branches_is_not_branching() {
        let step = ChainStepConfig::new("check", "api", "get_status", serde_json::json!({}));
        assert!(!step.has_branches());
    }

    #[test]
    fn chain_config_validate_valid_linear() {
        let config = ChainConfig::new("linear")
            .with_step(ChainStepConfig::new("a", "p", "t", serde_json::json!({})))
            .with_step(ChainStepConfig::new("b", "p", "t", serde_json::json!({})));
        assert!(config.validate().is_empty());
    }

    #[test]
    fn chain_config_validate_valid_branches() {
        let config = ChainConfig::new("branching")
            .with_step(
                ChainStepConfig::new("check", "api", "status", serde_json::json!({}))
                    .with_branch(BranchCondition::new(
                        "body.status",
                        BranchOperator::Eq,
                        Some(serde_json::json!("critical")),
                        "escalate",
                    ))
                    .with_default_next("log"),
            )
            .with_step(ChainStepConfig::new(
                "escalate",
                "pagerduty",
                "alert",
                serde_json::json!({}),
            ))
            .with_step(ChainStepConfig::new(
                "log",
                "logger",
                "info",
                serde_json::json!({}),
            ));
        assert!(config.validate().is_empty());
    }

    #[test]
    fn chain_config_validate_duplicate_names() {
        let config = ChainConfig::new("dupes")
            .with_step(ChainStepConfig::new("a", "p", "t", serde_json::json!({})))
            .with_step(ChainStepConfig::new("a", "p", "t", serde_json::json!({})));
        let errors = config.validate();
        assert!(!errors.is_empty());
        assert!(errors[0].contains("duplicate step name"));
    }

    #[test]
    fn chain_config_validate_bad_branch_target() {
        let config = ChainConfig::new("bad-target")
            .with_step(
                ChainStepConfig::new("a", "p", "t", serde_json::json!({})).with_branch(
                    BranchCondition::new(
                        "success",
                        BranchOperator::Eq,
                        Some(serde_json::json!(true)),
                        "nonexistent",
                    ),
                ),
            )
            .with_step(ChainStepConfig::new("b", "p", "t", serde_json::json!({})));
        let errors = config.validate();
        assert!(!errors.is_empty());
        assert!(errors[0].contains("non-existent step"));
    }

    #[test]
    fn chain_config_validate_cycle_detection() {
        // a -> b -> a (cycle)
        let config = ChainConfig::new("cycle")
            .with_step(
                ChainStepConfig::new("a", "p", "t", serde_json::json!({})).with_default_next("b"),
            )
            .with_step(
                ChainStepConfig::new("b", "p", "t", serde_json::json!({})).with_default_next("a"),
            );
        let errors = config.validate();
        assert!(!errors.is_empty());
        assert!(errors.iter().any(|e| e.contains("cycle detected")));
    }

    #[test]
    fn chain_config_step_index_map() {
        let config = ChainConfig::new("test")
            .with_step(ChainStepConfig::new(
                "alpha",
                "p",
                "t",
                serde_json::json!({}),
            ))
            .with_step(ChainStepConfig::new(
                "beta",
                "p",
                "t",
                serde_json::json!({}),
            ))
            .with_step(ChainStepConfig::new(
                "gamma",
                "p",
                "t",
                serde_json::json!({}),
            ));
        let map = config.step_index_map();
        assert_eq!(map.get("alpha"), Some(&0));
        assert_eq!(map.get("beta"), Some(&1));
        assert_eq!(map.get("gamma"), Some(&2));
    }

    #[test]
    fn branch_condition_serde_roundtrip() {
        let cond = BranchCondition::new(
            "body.status",
            BranchOperator::Eq,
            Some(serde_json::json!("critical")),
            "escalate",
        );
        let json = serde_json::to_string(&cond).unwrap();
        let back: BranchCondition = serde_json::from_str(&json).unwrap();
        assert_eq!(back.field, "body.status");
        assert_eq!(back.operator, BranchOperator::Eq);
        assert_eq!(back.target, "escalate");
    }

    #[test]
    fn chain_config_with_branches_serde_roundtrip() {
        let config = ChainConfig::new("branching")
            .with_step(
                ChainStepConfig::new("check", "api", "status", serde_json::json!({}))
                    .with_branch(BranchCondition::new(
                        "body.level",
                        BranchOperator::Eq,
                        Some(serde_json::json!("high")),
                        "escalate",
                    ))
                    .with_default_next("log"),
            )
            .with_step(ChainStepConfig::new(
                "escalate",
                "p",
                "t",
                serde_json::json!({}),
            ))
            .with_step(ChainStepConfig::new("log", "p", "t", serde_json::json!({})));

        let json = serde_json::to_string(&config).unwrap();
        let back: ChainConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.steps[0].branches.len(), 1);
        assert_eq!(back.steps[0].default_next.as_deref(), Some("log"));
        assert!(back.has_branches());
    }

    #[test]
    fn backward_compatible_deserialization_no_branches() {
        // Simulate old JSON without branches or default_next fields.
        let json = r#"{
            "name": "old-chain",
            "steps": [{
                "name": "s1",
                "provider": "p",
                "action_type": "t",
                "payload_template": {}
            }]
        }"#;
        let config: ChainConfig = serde_json::from_str(json).unwrap();
        assert_eq!(config.steps[0].branches.len(), 0);
        assert!(config.steps[0].default_next.is_none());
        assert!(!config.has_branches());
    }

    #[test]
    fn chain_config_validate_valid_with_multiple_branch_points() {
        // Chain: check -> (branch to escalate or warn) -> notify
        //        escalate -> notify
        //        warn -> notify
        let config = ChainConfig::new("multi-branch-points")
            .with_step(
                ChainStepConfig::new("check", "api", "status", serde_json::json!({}))
                    .with_branch(BranchCondition::new(
                        "body.severity",
                        BranchOperator::Eq,
                        Some(serde_json::json!("high")),
                        "escalate",
                    ))
                    .with_branch(BranchCondition::new(
                        "body.severity",
                        BranchOperator::Eq,
                        Some(serde_json::json!("low")),
                        "warn",
                    ))
                    .with_default_next("notify"),
            )
            .with_step(
                ChainStepConfig::new("escalate", "pagerduty", "alert", serde_json::json!({}))
                    .with_default_next("notify"),
            )
            .with_step(
                ChainStepConfig::new("warn", "slack", "message", serde_json::json!({}))
                    .with_default_next("notify"),
            )
            .with_step(ChainStepConfig::new(
                "notify",
                "email",
                "send",
                serde_json::json!({}),
            ));
        assert!(
            config.validate().is_empty(),
            "valid chain with multiple branch points should have no errors"
        );
        assert!(config.has_branches());
    }

    #[test]
    fn chain_config_validate_default_next_to_nonexistent_step() {
        let config = ChainConfig::new("bad-default")
            .with_step(
                ChainStepConfig::new("a", "p", "t", serde_json::json!({}))
                    .with_default_next("ghost"),
            )
            .with_step(ChainStepConfig::new("b", "p", "t", serde_json::json!({})));
        let errors = config.validate();
        assert!(!errors.is_empty());
        assert!(
            errors
                .iter()
                .any(|e| e.contains("default_next") && e.contains("ghost")),
            "should report default_next targeting non-existent step, got: {errors:?}"
        );
    }

    #[test]
    fn chain_config_validate_complex_cycle_a_b_c_a() {
        // A -> B -> C -> A (cycle through three steps)
        let config = ChainConfig::new("complex-cycle")
            .with_step(
                ChainStepConfig::new("a", "p", "t", serde_json::json!({})).with_default_next("b"),
            )
            .with_step(
                ChainStepConfig::new("b", "p", "t", serde_json::json!({})).with_default_next("c"),
            )
            .with_step(
                ChainStepConfig::new("c", "p", "t", serde_json::json!({})).with_default_next("a"),
            );
        let errors = config.validate();
        assert!(
            errors.iter().any(|e| e.contains("cycle detected")),
            "should detect A->B->C->A cycle, got: {errors:?}"
        );
    }

    #[test]
    fn backward_compatible_chain_state_deserialization() {
        // Simulate old ChainState JSON without execution_path or sub-chain fields.
        let json = serde_json::json!({
            "chain_id": "abc",
            "chain_name": "test",
            "origin_action": {
                "id": "id1",
                "namespace": "ns",
                "tenant": "t",
                "provider": "p",
                "action_type": "at",
                "payload": {},
                "created_at": "2026-01-01T00:00:00Z"
            },
            "current_step": 0,
            "total_steps": 1,
            "status": "running",
            "step_results": [null],
            "started_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z",
            "namespace": "ns",
            "tenant": "t"
        });
        let state: ChainState = serde_json::from_value(json).unwrap();
        assert!(state.execution_path.is_empty());
        assert!(state.parent_chain_id.is_none());
        assert!(state.parent_step_index.is_none());
        assert!(state.child_chain_ids.is_empty());
    }

    #[test]
    fn new_sub_chain_constructor() {
        let step = ChainStepConfig::new_sub_chain("invoke-notify", "notify-chain");
        assert_eq!(step.name, "invoke-notify");
        assert_eq!(step.sub_chain.as_deref(), Some("notify-chain"));
        assert!(step.provider.is_empty());
        assert!(step.action_type.is_empty());
        assert!(step.is_sub_chain());
    }

    #[test]
    fn regular_step_is_not_sub_chain() {
        let step = ChainStepConfig::new("do-thing", "provider-a", "action", serde_json::json!({}));
        assert!(!step.is_sub_chain());
    }

    #[test]
    fn sub_chain_step_with_branches() {
        let step = ChainStepConfig::new_sub_chain("invoke", "child-chain")
            .with_branch(BranchCondition::new(
                "success",
                BranchOperator::Eq,
                Some(serde_json::Value::Bool(true)),
                "next-step",
            ))
            .with_on_failure(StepFailurePolicy::Skip);
        assert!(step.is_sub_chain());
        assert!(step.has_branches());
        assert_eq!(step.on_failure, Some(StepFailurePolicy::Skip));
    }

    #[test]
    fn validate_rejects_sub_chain_with_provider() {
        let config = ChainConfig::new("bad").with_step({
            let mut step =
                ChainStepConfig::new("s1", "provider-a", "action", serde_json::json!({}));
            step.sub_chain = Some("other-chain".into());
            step
        });
        let errors = config.validate();
        assert!(errors.iter().any(|e| e.contains("mutually exclusive")));
    }

    #[test]
    fn validate_chain_graph_no_cycles() {
        let mut chains = HashMap::new();
        chains.insert(
            "parent".into(),
            ChainConfig::new("parent")
                .with_step(ChainStepConfig::new_sub_chain("s1", "child"))
                .with_step(ChainStepConfig::new("s2", "p", "t", serde_json::json!({}))),
        );
        chains.insert(
            "child".into(),
            ChainConfig::new("child").with_step(ChainStepConfig::new(
                "s1",
                "p",
                "t",
                serde_json::json!({}),
            )),
        );
        assert!(validate_chain_graph(&chains).is_empty());
    }

    #[test]
    fn validate_chain_graph_direct_cycle() {
        let mut chains = HashMap::new();
        chains.insert(
            "a".into(),
            ChainConfig::new("a").with_step(ChainStepConfig::new_sub_chain("s1", "b")),
        );
        chains.insert(
            "b".into(),
            ChainConfig::new("b").with_step(ChainStepConfig::new_sub_chain("s1", "a")),
        );
        let errors = validate_chain_graph(&chains);
        assert!(errors.iter().any(|e| e.contains("cycle")));
    }

    #[test]
    fn validate_chain_graph_transitive_cycle() {
        let mut chains = HashMap::new();
        chains.insert(
            "a".into(),
            ChainConfig::new("a").with_step(ChainStepConfig::new_sub_chain("s1", "b")),
        );
        chains.insert(
            "b".into(),
            ChainConfig::new("b").with_step(ChainStepConfig::new_sub_chain("s1", "c")),
        );
        chains.insert(
            "c".into(),
            ChainConfig::new("c").with_step(ChainStepConfig::new_sub_chain("s1", "a")),
        );
        let errors = validate_chain_graph(&chains);
        assert!(errors.iter().any(|e| e.contains("cycle")));
    }

    #[test]
    fn validate_chain_graph_self_reference() {
        let mut chains = HashMap::new();
        chains.insert(
            "self-ref".into(),
            ChainConfig::new("self-ref")
                .with_step(ChainStepConfig::new_sub_chain("s1", "self-ref")),
        );
        let errors = validate_chain_graph(&chains);
        assert!(errors.iter().any(|e| e.contains("cycle")));
    }

    #[test]
    fn validate_chain_graph_unknown_reference() {
        let mut chains = HashMap::new();
        chains.insert(
            "parent".into(),
            ChainConfig::new("parent")
                .with_step(ChainStepConfig::new_sub_chain("s1", "nonexistent")),
        );
        let errors = validate_chain_graph(&chains);
        assert!(errors.iter().any(|e| e.contains("unknown sub-chain")));
    }

    #[test]
    fn waiting_sub_chain_status_serde() {
        let json = serde_json::to_string(&ChainStatus::WaitingSubChain).unwrap();
        assert_eq!(json, "\"waiting_sub_chain\"");
        let back: ChainStatus = serde_json::from_str(&json).unwrap();
        assert_eq!(back, ChainStatus::WaitingSubChain);
    }

    #[test]
    fn sub_chain_step_serde_roundtrip() {
        let step = ChainStepConfig::new_sub_chain("invoke-notify", "notify-chain").with_delay(10);
        let json = serde_json::to_string(&step).unwrap();
        let back: ChainStepConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.sub_chain.as_deref(), Some("notify-chain"));
        assert!(back.is_sub_chain());
        assert!(back.provider.is_empty());
        assert_eq!(back.delay_seconds, Some(10));
    }

    #[test]
    fn backward_compatible_step_deserialization_no_sub_chain() {
        let json = r#"{
            "name": "old-step",
            "provider": "p",
            "action_type": "t",
            "payload_template": {}
        }"#;
        let step: ChainStepConfig = serde_json::from_str(json).unwrap();
        assert!(step.sub_chain.is_none());
        assert!(!step.is_sub_chain());
    }

    #[test]
    fn branch_condition_evaluate_gt_number() {
        let cond = BranchCondition::new(
            "body.count",
            BranchOperator::Gt,
            Some(serde_json::json!(5)),
            "high",
        );
        // count=10 > 5 → true
        let result_true = StepResult {
            step_name: "check".into(),
            success: true,
            response_body: Some(serde_json::json!({"count": 10})),
            error: None,
            completed_at: Utc::now(),
            attempt: None,
            started_at: None,
        };
        assert!(cond.evaluate(&result_true));

        // count=3 > 5 → false
        let result_false = StepResult {
            step_name: "check".into(),
            success: true,
            response_body: Some(serde_json::json!({"count": 3})),
            error: None,
            completed_at: Utc::now(),
            attempt: None,
            started_at: None,
        };
        assert!(!cond.evaluate(&result_false));
    }

    #[test]
    fn branch_condition_evaluate_lt_number() {
        let cond = BranchCondition::new(
            "body.count",
            BranchOperator::Lt,
            Some(serde_json::json!(5)),
            "low",
        );
        // count=3 < 5 → true
        let result_true = StepResult {
            step_name: "check".into(),
            success: true,
            response_body: Some(serde_json::json!({"count": 3})),
            error: None,
            completed_at: Utc::now(),
            attempt: None,
            started_at: None,
        };
        assert!(cond.evaluate(&result_true));

        // count=10 < 5 → false
        let result_false = StepResult {
            step_name: "check".into(),
            success: true,
            response_body: Some(serde_json::json!({"count": 10})),
            error: None,
            completed_at: Utc::now(),
            attempt: None,
            started_at: None,
        };
        assert!(!cond.evaluate(&result_false));
    }

    #[test]
    fn branch_condition_evaluate_gte_number() {
        let cond = BranchCondition::new(
            "body.count",
            BranchOperator::Gte,
            Some(serde_json::json!(5)),
            "at-least",
        );
        // count=10 >= 5 → true
        let result_above = StepResult {
            step_name: "check".into(),
            success: true,
            response_body: Some(serde_json::json!({"count": 10})),
            error: None,
            completed_at: Utc::now(),
            attempt: None,
            started_at: None,
        };
        assert!(cond.evaluate(&result_above));

        // count=5 >= 5 → true (boundary)
        let result_equal = StepResult {
            step_name: "check".into(),
            success: true,
            response_body: Some(serde_json::json!({"count": 5})),
            error: None,
            completed_at: Utc::now(),
            attempt: None,
            started_at: None,
        };
        assert!(cond.evaluate(&result_equal));

        // count=3 >= 5 → false
        let result_below = StepResult {
            step_name: "check".into(),
            success: true,
            response_body: Some(serde_json::json!({"count": 3})),
            error: None,
            completed_at: Utc::now(),
            attempt: None,
            started_at: None,
        };
        assert!(!cond.evaluate(&result_below));
    }

    #[test]
    fn branch_condition_evaluate_lte_number() {
        let cond = BranchCondition::new(
            "body.count",
            BranchOperator::Lte,
            Some(serde_json::json!(5)),
            "at-most",
        );
        // count=3 <= 5 → true
        let result_below = StepResult {
            step_name: "check".into(),
            success: true,
            response_body: Some(serde_json::json!({"count": 3})),
            error: None,
            completed_at: Utc::now(),
            attempt: None,
            started_at: None,
        };
        assert!(cond.evaluate(&result_below));

        // count=5 <= 5 → true (boundary)
        let result_equal = StepResult {
            step_name: "check".into(),
            success: true,
            response_body: Some(serde_json::json!({"count": 5})),
            error: None,
            completed_at: Utc::now(),
            attempt: None,
            started_at: None,
        };
        assert!(cond.evaluate(&result_equal));

        // count=10 <= 5 → false
        let result_above = StepResult {
            step_name: "check".into(),
            success: true,
            response_body: Some(serde_json::json!({"count": 10})),
            error: None,
            completed_at: Utc::now(),
            attempt: None,
            started_at: None,
        };
        assert!(!cond.evaluate(&result_above));
    }

    #[test]
    fn branch_condition_evaluate_gt_string() {
        let cond = BranchCondition::new(
            "body.grade",
            BranchOperator::Gt,
            Some(serde_json::json!("a")),
            "after-a",
        );
        // "b" > "a" lexicographically → true
        let result_true = StepResult {
            step_name: "check".into(),
            success: true,
            response_body: Some(serde_json::json!({"grade": "b"})),
            error: None,
            completed_at: Utc::now(),
            attempt: None,
            started_at: None,
        };
        assert!(cond.evaluate(&result_true));

        // "a" > "a" → false (not strictly greater)
        let result_equal = StepResult {
            step_name: "check".into(),
            success: true,
            response_body: Some(serde_json::json!({"grade": "a"})),
            error: None,
            completed_at: Utc::now(),
            attempt: None,
            started_at: None,
        };
        assert!(!cond.evaluate(&result_equal));
    }

    #[test]
    fn branch_condition_evaluate_numeric_type_mismatch() {
        // Field value is a string, condition value is a number → false
        let cond = BranchCondition::new(
            "body.count",
            BranchOperator::Gt,
            Some(serde_json::json!(5)),
            "step",
        );
        let result = StepResult {
            step_name: "check".into(),
            success: true,
            response_body: Some(serde_json::json!({"count": "not-a-number"})),
            error: None,
            completed_at: Utc::now(),
            attempt: None,
            started_at: None,
        };
        assert!(!cond.evaluate(&result));
    }

    #[test]
    fn branch_condition_evaluate_gt_missing_field() {
        let cond = BranchCondition::new(
            "body.nonexistent",
            BranchOperator::Gt,
            Some(serde_json::json!(5)),
            "step",
        );
        let result = StepResult {
            step_name: "check".into(),
            success: true,
            response_body: Some(serde_json::json!({"other": 10})),
            error: None,
            completed_at: Utc::now(),
            attempt: None,
            started_at: None,
        };
        assert!(!cond.evaluate(&result));
    }

    #[test]
    fn branch_condition_evaluate_gt_no_value() {
        // Gt without a comparison value → false
        let cond = BranchCondition::new("body.count", BranchOperator::Gt, None, "step");
        let result = StepResult {
            step_name: "check".into(),
            success: true,
            response_body: Some(serde_json::json!({"count": 10})),
            error: None,
            completed_at: Utc::now(),
            attempt: None,
            started_at: None,
        };
        assert!(!cond.evaluate(&result));
    }

    #[test]
    fn branch_operator_serde_roundtrip_numeric() {
        let operators = vec![
            (BranchOperator::Eq, "\"eq\""),
            (BranchOperator::Neq, "\"neq\""),
            (BranchOperator::Contains, "\"contains\""),
            (BranchOperator::Exists, "\"exists\""),
            (BranchOperator::Gt, "\"gt\""),
            (BranchOperator::Lt, "\"lt\""),
            (BranchOperator::Gte, "\"gte\""),
            (BranchOperator::Lte, "\"lte\""),
        ];
        for (op, expected_json) in &operators {
            let json = serde_json::to_string(op).unwrap();
            assert_eq!(&json, expected_json, "serialization mismatch for {op:?}");
            let back: BranchOperator = serde_json::from_str(&json).unwrap();
            assert_eq!(&back, op, "deserialization mismatch for {expected_json}");
        }
    }

    // -- Parallel step tests ------------------------------------------------

    #[test]
    fn parallel_join_policy_defaults() {
        assert_eq!(ParallelJoinPolicy::default(), ParallelJoinPolicy::All);
    }

    #[test]
    fn parallel_failure_policy_defaults() {
        assert_eq!(
            ParallelFailurePolicy::default(),
            ParallelFailurePolicy::FailFast
        );
    }

    #[test]
    fn parallel_step_constructor() {
        let group = ParallelStepGroup {
            steps: vec![
                ChainStepConfig::new("notify_slack", "slack", "send", serde_json::json!({})),
                ChainStepConfig::new("notify_email", "email", "send", serde_json::json!({})),
            ],
            join: ParallelJoinPolicy::All,
            on_failure: ParallelFailurePolicy::FailFast,
            timeout_seconds: Some(30),
            max_concurrency: None,
        };
        let step = ChainStepConfig::new_parallel("fan-out", group);
        assert_eq!(step.name, "fan-out");
        assert!(step.is_parallel());
        assert!(!step.is_sub_chain());
        assert!(step.provider.is_empty());
        assert_eq!(step.parallel.as_ref().unwrap().steps.len(), 2);
        assert_eq!(step.parallel.as_ref().unwrap().timeout_seconds, Some(30));
    }

    #[test]
    fn parallel_step_is_parallel() {
        let group = ParallelStepGroup {
            steps: vec![ChainStepConfig::new("a", "p", "t", serde_json::json!({}))],
            join: ParallelJoinPolicy::Any,
            on_failure: ParallelFailurePolicy::BestEffort,
            timeout_seconds: None,
            max_concurrency: None,
        };
        let step =
            ChainStepConfig::new("test", "p", "t", serde_json::json!({})).with_parallel(group);
        assert!(step.is_parallel());
    }

    #[test]
    fn step_kind_matches_each_constructor() {
        let provider = ChainStepConfig::new("a", "email", "send", serde_json::json!({}));
        assert!(matches!(provider.kind(), StepKind::Provider));

        let sub = ChainStepConfig::new_sub_chain("b", "child");
        assert!(matches!(sub.kind(), StepKind::SubChain("child")));

        let group = ParallelStepGroup {
            steps: vec![ChainStepConfig::new("x", "p", "t", serde_json::json!({}))],
            join: ParallelJoinPolicy::All,
            on_failure: ParallelFailurePolicy::FailFast,
            timeout_seconds: None,
            max_concurrency: None,
        };
        let parallel = ChainStepConfig::new_parallel("c", group);
        assert!(matches!(parallel.kind(), StepKind::Parallel(g) if g.steps.len() == 1));

        let timer = ChainStepConfig::new_timer(
            "d",
            TimerStepConfig {
                duration_seconds: Some(60),
                until: None,
            },
        );
        assert!(matches!(
            timer.kind(),
            StepKind::Timer(t) if t.duration_seconds == Some(60)
        ));

        let signal = ChainStepConfig::new_wait_for_signal(
            "e",
            SignalStepConfig {
                signal_name: "approved".into(),
                timeout_seconds: None,
                on_timeout: None,
            },
        );
        assert!(matches!(
            signal.kind(),
            StepKind::Signal(s) if s.signal_name == "approved"
        ));

        let worker = ChainStepConfig::new_worker(
            "f",
            WorkerStepConfig {
                queue: "builds".into(),
                action_type: None,
                timeout_seconds: None,
                max_attempts: None,
            },
            serde_json::json!({}),
        );
        assert!(matches!(
            worker.kind(),
            StepKind::Worker(w) if w.queue == "builds"
        ));

        let dispatch = ChainStepConfig::new_dispatch(
            "g",
            DispatchStepConfig {
                provider: "router".into(),
                action_type: "detector.verdict".into(),
                dedup_key: Some("{{chain_id}}".into()),
                inherit_metadata: true,
            },
            serde_json::json!({}),
        );
        assert!(matches!(
            dispatch.kind(),
            StepKind::Dispatch(d) if d.provider == "router"
        ));
    }

    #[test]
    fn step_kind_precedence_on_invalid_multi_kind_step() {
        // An (invalid) step setting several kinds resolves by the documented
        // precedence — timer wins over worker, worker over sub_chain.
        let mut step = ChainStepConfig::new_sub_chain("multi", "child");
        step.worker = Some(WorkerStepConfig {
            queue: "q".into(),
            action_type: None,
            timeout_seconds: None,
            max_attempts: None,
        });
        assert!(matches!(step.kind(), StepKind::Worker(_)));
        step.timer = Some(TimerStepConfig {
            duration_seconds: Some(1),
            until: None,
        });
        assert!(matches!(step.kind(), StepKind::Timer(_)));
        // validate() still sees every field set on the invalid step.
        let config = ChainConfig::new("c").with_step(step);
        assert!(
            config
                .validate()
                .iter()
                .any(|e| e.contains("multiple step kinds"))
        );
    }

    #[test]
    fn step_kind_labels_match_definition_field_names() {
        let group = ParallelStepGroup {
            steps: vec![],
            join: ParallelJoinPolicy::All,
            on_failure: ParallelFailurePolicy::FailFast,
            timeout_seconds: None,
            max_concurrency: None,
        };
        let timer = TimerStepConfig {
            duration_seconds: Some(1),
            until: None,
        };
        let signal = SignalStepConfig {
            signal_name: "s".into(),
            timeout_seconds: None,
            on_timeout: None,
        };
        let worker = WorkerStepConfig {
            queue: "q".into(),
            action_type: None,
            timeout_seconds: None,
            max_attempts: None,
        };
        let dispatch = DispatchStepConfig {
            provider: "p".into(),
            action_type: "a".into(),
            dedup_key: None,
            inherit_metadata: true,
        };
        assert_eq!(StepKind::Provider.label(), "provider");
        assert_eq!(StepKind::SubChain("c").label(), "sub_chain");
        assert_eq!(StepKind::Parallel(&group).label(), "parallel");
        assert_eq!(StepKind::Timer(&timer).label(), "timer");
        assert_eq!(StepKind::Signal(&signal).label(), "wait_for_signal");
        assert_eq!(StepKind::Worker(&worker).label(), "worker");
        assert_eq!(StepKind::Dispatch(&dispatch).label(), "dispatch");
    }

    #[test]
    fn dispatch_step_validates_target_and_exclusivity() {
        let valid = ChainStepConfig::new_dispatch(
            "route",
            DispatchStepConfig {
                provider: "router".into(),
                action_type: "detector.verdict".into(),
                dedup_key: Some("{{origin.dedup_key}}:policy-v2".into()),
                inherit_metadata: true,
            },
            serde_json::json!({"verdict": "{{prev.body}}"}),
        );
        assert_eq!(
            ChainConfig::new("valid").with_step(valid).validate(),
            Vec::<String>::new()
        );

        let mut invalid = ChainStepConfig::new_dispatch(
            "route",
            DispatchStepConfig {
                provider: String::new(),
                action_type: String::new(),
                dedup_key: Some(String::new()),
                inherit_metadata: false,
            },
            serde_json::json!({}),
        );
        invalid.provider = "direct-provider".into();
        let errors = ChainConfig::new("invalid").with_step(invalid).validate();
        assert!(
            errors
                .iter()
                .any(|error| error.contains("multiple step kinds"))
        );
        assert!(
            errors
                .iter()
                .any(|error| error.contains("non-empty `provider`"))
        );
        assert!(
            errors
                .iter()
                .any(|error| error.contains("non-empty `action_type`"))
        );
        assert!(
            errors
                .iter()
                .any(|error| error.contains("empty `dedup_key`"))
        );
    }

    #[test]
    fn parallel_step_serde_roundtrip() {
        let group = ParallelStepGroup {
            steps: vec![
                ChainStepConfig::new("a", "p1", "t1", serde_json::json!({"key": "val"})),
                ChainStepConfig::new("b", "p2", "t2", serde_json::json!({})),
            ],
            join: ParallelJoinPolicy::Any,
            on_failure: ParallelFailurePolicy::BestEffort,
            timeout_seconds: Some(60),
            max_concurrency: None,
        };
        let step = ChainStepConfig::new_parallel("parallel-step", group);
        let json = serde_json::to_string(&step).unwrap();
        let back: ChainStepConfig = serde_json::from_str(&json).unwrap();
        assert!(back.is_parallel());
        let g = back.parallel.unwrap();
        assert_eq!(g.steps.len(), 2);
        assert_eq!(g.join, ParallelJoinPolicy::Any);
        assert_eq!(g.on_failure, ParallelFailurePolicy::BestEffort);
        assert_eq!(g.timeout_seconds, Some(60));
    }

    #[test]
    fn backward_compatible_step_deserialization_no_parallel() {
        let json = r#"{
            "name": "old-step",
            "provider": "p",
            "action_type": "t",
            "payload_template": {}
        }"#;
        let step: ChainStepConfig = serde_json::from_str(json).unwrap();
        assert!(!step.is_parallel());
        assert!(step.parallel.is_none());
    }

    #[test]
    fn validate_rejects_empty_parallel_group() {
        let group = ParallelStepGroup {
            steps: vec![],
            join: ParallelJoinPolicy::All,
            on_failure: ParallelFailurePolicy::FailFast,
            timeout_seconds: None,
            max_concurrency: None,
        };
        let config = ChainConfig::new("bad").with_step(ChainStepConfig::new_parallel("p", group));
        let errors = config.validate();
        assert!(errors.iter().any(|e| e.contains("at least one sub-step")));
    }

    #[test]
    fn validate_rejects_nested_parallel() {
        let inner = ParallelStepGroup {
            steps: vec![ChainStepConfig::new(
                "inner",
                "p",
                "t",
                serde_json::json!({}),
            )],
            join: ParallelJoinPolicy::All,
            on_failure: ParallelFailurePolicy::FailFast,
            timeout_seconds: None,
            max_concurrency: None,
        };
        let outer = ParallelStepGroup {
            steps: vec![ChainStepConfig::new_parallel("nested", inner)],
            join: ParallelJoinPolicy::All,
            on_failure: ParallelFailurePolicy::FailFast,
            timeout_seconds: None,
            max_concurrency: None,
        };
        let config = ChainConfig::new("bad").with_step(ChainStepConfig::new_parallel("p", outer));
        let errors = config.validate();
        assert!(errors.iter().any(|e| e.contains("nested parallel")));
    }

    #[test]
    fn validate_rejects_sub_chain_in_parallel() {
        let group = ParallelStepGroup {
            steps: vec![ChainStepConfig::new_sub_chain("invoke", "other-chain")],
            join: ParallelJoinPolicy::All,
            on_failure: ParallelFailurePolicy::FailFast,
            timeout_seconds: None,
            max_concurrency: None,
        };
        let config = ChainConfig::new("bad").with_step(ChainStepConfig::new_parallel("p", group));
        let errors = config.validate();
        assert!(errors.iter().any(|e| e.contains("sub-chains not allowed")));
    }

    #[test]
    fn validate_rejects_branches_on_parallel_sub_step() {
        let group = ParallelStepGroup {
            steps: vec![
                ChainStepConfig::new("a", "p", "t", serde_json::json!({})).with_default_next("b"),
            ],
            join: ParallelJoinPolicy::All,
            on_failure: ParallelFailurePolicy::FailFast,
            timeout_seconds: None,
            max_concurrency: None,
        };
        let config = ChainConfig::new("bad")
            .with_step(ChainStepConfig::new_parallel("p", group))
            .with_step(ChainStepConfig::new("b", "p", "t", serde_json::json!({})));
        let errors = config.validate();
        assert!(errors.iter().any(|e| e.contains("branches not allowed")));
    }

    #[test]
    fn validate_rejects_duplicate_sub_step_names() {
        let group = ParallelStepGroup {
            steps: vec![
                ChainStepConfig::new("dup", "p1", "t1", serde_json::json!({})),
                ChainStepConfig::new("dup", "p2", "t2", serde_json::json!({})),
            ],
            join: ParallelJoinPolicy::All,
            on_failure: ParallelFailurePolicy::FailFast,
            timeout_seconds: None,
            max_concurrency: None,
        };
        let config = ChainConfig::new("bad").with_step(ChainStepConfig::new_parallel("p", group));
        let errors = config.validate();
        assert!(errors.iter().any(|e| e.contains("duplicate sub-step name")));
    }

    #[test]
    fn validate_rejects_sub_step_name_conflict_with_chain_step() {
        let group = ParallelStepGroup {
            steps: vec![ChainStepConfig::new(
                "conflicting",
                "p1",
                "t1",
                serde_json::json!({}),
            )],
            join: ParallelJoinPolicy::All,
            on_failure: ParallelFailurePolicy::FailFast,
            timeout_seconds: None,
            max_concurrency: None,
        };
        let config = ChainConfig::new("bad")
            .with_step(ChainStepConfig::new_parallel("p", group))
            .with_step(ChainStepConfig::new(
                "conflicting",
                "p",
                "t",
                serde_json::json!({}),
            ));
        let errors = config.validate();
        assert!(
            errors
                .iter()
                .any(|e| e.contains("conflicts with top-level"))
        );
    }

    #[test]
    fn validate_allows_branches_on_parent_parallel_step() {
        let group = ParallelStepGroup {
            steps: vec![
                ChainStepConfig::new("notify_slack", "slack", "send", serde_json::json!({})),
                ChainStepConfig::new("notify_email", "email", "send", serde_json::json!({})),
            ],
            join: ParallelJoinPolicy::All,
            on_failure: ParallelFailurePolicy::FailFast,
            timeout_seconds: None,
            max_concurrency: None,
        };
        let config = ChainConfig::new("good")
            .with_step(
                ChainStepConfig::new_parallel("fan-out", group)
                    .with_branch(BranchCondition::new(
                        "success",
                        BranchOperator::Eq,
                        Some(serde_json::Value::Bool(true)),
                        "done",
                    ))
                    .with_default_next("fallback"),
            )
            .with_step(ChainStepConfig::new(
                "done",
                "p",
                "t",
                serde_json::json!({}),
            ))
            .with_step(ChainStepConfig::new(
                "fallback",
                "p",
                "t",
                serde_json::json!({}),
            ));
        assert!(
            config.validate().is_empty(),
            "parent parallel step with branches should be valid"
        );
    }

    #[test]
    fn parallel_execution_state_serde_roundtrip() {
        let state = ParallelExecutionState {
            step_name: "fan-out".into(),
            step_index: 1,
            sub_steps: HashMap::from([
                ("a".into(), ParallelSubStepStatus::Completed),
                ("b".into(), ParallelSubStepStatus::Running),
            ]),
            started_at: Utc::now(),
            expires_at: None,
        };
        let json = serde_json::to_string(&state).unwrap();
        let back: ParallelExecutionState = serde_json::from_str(&json).unwrap();
        assert_eq!(back.step_name, "fan-out");
        assert_eq!(back.sub_steps.len(), 2);
        assert_eq!(
            back.sub_steps.get("a"),
            Some(&ParallelSubStepStatus::Completed)
        );
    }

    #[test]
    fn chain_state_with_parallel_fields_serde_roundtrip() {
        let json = serde_json::json!({
            "chain_id": "abc",
            "chain_name": "test",
            "origin_action": {
                "id": "id1",
                "namespace": "ns",
                "tenant": "t",
                "provider": "p",
                "action_type": "at",
                "payload": {},
                "created_at": "2026-01-01T00:00:00Z"
            },
            "current_step": 0,
            "total_steps": 1,
            "status": "waiting_parallel",
            "step_results": [null],
            "started_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z",
            "namespace": "ns",
            "tenant": "t",
            "parallel_sub_results": {
                "notify_slack": {
                    "step_name": "notify_slack",
                    "success": true,
                    "response_body": {"ok": true},
                    "error": null,
                    "completed_at": "2026-01-01T00:00:01Z"
                }
            }
        });
        let state: ChainState = serde_json::from_value(json).unwrap();
        assert_eq!(state.status, ChainStatus::WaitingParallel);
        assert_eq!(state.parallel_sub_results.len(), 1);
        assert!(
            state
                .parallel_sub_results
                .get("notify_slack")
                .unwrap()
                .success
        );
    }

    #[test]
    fn backward_compatible_chain_state_no_parallel_fields() {
        // Old JSON without parallel_state or parallel_sub_results.
        let json = serde_json::json!({
            "chain_id": "abc",
            "chain_name": "test",
            "origin_action": {
                "id": "id1",
                "namespace": "ns",
                "tenant": "t",
                "provider": "p",
                "action_type": "at",
                "payload": {},
                "created_at": "2026-01-01T00:00:00Z"
            },
            "current_step": 0,
            "total_steps": 1,
            "status": "running",
            "step_results": [null],
            "started_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z",
            "namespace": "ns",
            "tenant": "t"
        });
        let state: ChainState = serde_json::from_value(json).unwrap();
        assert!(state.parallel_state.is_none());
        assert!(state.parallel_sub_results.is_empty());
    }

    #[test]
    fn waiting_parallel_status_serde() {
        let json = serde_json::to_string(&ChainStatus::WaitingParallel).unwrap();
        assert_eq!(json, "\"waiting_parallel\"");
        let back: ChainStatus = serde_json::from_str(&json).unwrap();
        assert_eq!(back, ChainStatus::WaitingParallel);
    }

    #[test]
    fn validate_rejects_parallel_with_provider() {
        let group = ParallelStepGroup {
            steps: vec![ChainStepConfig::new("a", "p", "t", serde_json::json!({}))],
            join: ParallelJoinPolicy::All,
            on_failure: ParallelFailurePolicy::FailFast,
            timeout_seconds: None,
            max_concurrency: None,
        };
        let config = ChainConfig::new("bad").with_step({
            let mut step =
                ChainStepConfig::new("s1", "provider-a", "action", serde_json::json!({}));
            step.parallel = Some(Box::new(group));
            step
        });
        let errors = config.validate();
        assert!(errors.iter().any(|e| e.contains("parallel")
            && e.contains("provider")
            && e.contains("mutually exclusive")));
    }

    #[test]
    fn validate_rejects_parallel_with_sub_chain() {
        let group = ParallelStepGroup {
            steps: vec![ChainStepConfig::new("a", "p", "t", serde_json::json!({}))],
            join: ParallelJoinPolicy::All,
            on_failure: ParallelFailurePolicy::FailFast,
            timeout_seconds: None,
            max_concurrency: None,
        };
        let config = ChainConfig::new("bad").with_step({
            let mut step = ChainStepConfig::new_sub_chain("s1", "other");
            step.parallel = Some(Box::new(group));
            step
        });
        let errors = config.validate();
        assert!(errors.iter().any(|e| e.contains("parallel")
            && e.contains("sub_chain")
            && e.contains("mutually exclusive")));
    }

    #[test]
    fn validate_rejects_zero_max_concurrency() {
        let group = ParallelStepGroup {
            steps: vec![ChainStepConfig::new("a", "p", "t", serde_json::json!({}))],
            join: ParallelJoinPolicy::All,
            on_failure: ParallelFailurePolicy::FailFast,
            timeout_seconds: None,
            max_concurrency: Some(0),
        };
        let config = ChainConfig::new("bad").with_step(ChainStepConfig::new_parallel("p", group));
        let errors = config.validate();
        assert!(errors.iter().any(|e| e.contains("max_concurrency")));
    }

    #[test]
    fn validate_accepts_valid_max_concurrency() {
        let group = ParallelStepGroup {
            steps: vec![
                ChainStepConfig::new("a", "p1", "t1", serde_json::json!({})),
                ChainStepConfig::new("b", "p2", "t2", serde_json::json!({})),
            ],
            join: ParallelJoinPolicy::All,
            on_failure: ParallelFailurePolicy::FailFast,
            timeout_seconds: None,
            max_concurrency: Some(2),
        };
        let config = ChainConfig::new("good").with_step(ChainStepConfig::new_parallel("p", group));
        let errors = config.validate();
        assert!(errors.is_empty(), "expected no errors: {errors:?}");
    }

    #[test]
    fn retry_policy_compute_delay_fixed() {
        let policy = RetryPolicy {
            max_retries: 3,
            backoff_ms: 1000,
            strategy: RetryBackoffStrategy::Fixed,
            jitter_ms: None,
        };
        assert_eq!(policy.compute_delay_ms(1), 1000);
        assert_eq!(policy.compute_delay_ms(2), 1000);
        assert_eq!(policy.compute_delay_ms(3), 1000);
    }

    #[test]
    fn retry_policy_compute_delay_linear() {
        let policy = RetryPolicy {
            max_retries: 3,
            backoff_ms: 500,
            strategy: RetryBackoffStrategy::Linear,
            jitter_ms: None,
        };
        assert_eq!(policy.compute_delay_ms(1), 500);
        assert_eq!(policy.compute_delay_ms(2), 1000);
        assert_eq!(policy.compute_delay_ms(3), 1500);
    }

    #[test]
    fn retry_policy_compute_delay_exponential() {
        let policy = RetryPolicy {
            max_retries: 3,
            backoff_ms: 100,
            strategy: RetryBackoffStrategy::Exponential,
            jitter_ms: None,
        };
        assert_eq!(policy.compute_delay_ms(1), 100);
        assert_eq!(policy.compute_delay_ms(2), 200);
        assert_eq!(policy.compute_delay_ms(3), 400);
    }

    #[test]
    fn retry_policy_compute_delay_with_jitter() {
        let policy = RetryPolicy {
            max_retries: 3,
            backoff_ms: 1000,
            strategy: RetryBackoffStrategy::Fixed,
            jitter_ms: Some(200),
        };
        // Deterministic jitter: base + jitter/2 = 1000 + 100 = 1100
        assert_eq!(policy.compute_delay_ms(1), 1100);
    }

    #[test]
    fn retry_policy_serde_roundtrip() {
        let policy = RetryPolicy {
            max_retries: 5,
            backoff_ms: 2000,
            strategy: RetryBackoffStrategy::Exponential,
            jitter_ms: Some(500),
        };
        let json = serde_json::to_string(&policy).unwrap();
        let parsed: RetryPolicy = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.max_retries, 5);
        assert_eq!(parsed.backoff_ms, 2000);
        assert_eq!(parsed.strategy, RetryBackoffStrategy::Exponential);
        assert_eq!(parsed.jitter_ms, Some(500));
    }

    #[test]
    fn validate_rejects_retry_on_sub_chain() {
        let mut config = ChainConfig::new("test")
            .with_step(ChainStepConfig::new_sub_chain("step1", "other-chain"));
        config.steps[0].retry = Some(RetryPolicy {
            max_retries: 3,
            backoff_ms: 1000,
            strategy: RetryBackoffStrategy::Fixed,
            jitter_ms: None,
        });
        let errors = config.validate();
        assert!(
            errors
                .iter()
                .any(|e| e.contains("retry") && e.contains("sub-chain"))
        );
    }

    #[test]
    fn validate_rejects_retry_on_parallel() {
        let group = ParallelStepGroup {
            steps: vec![ChainStepConfig::new(
                "sub1",
                "p",
                "a",
                serde_json::json!({}),
            )],
            join: ParallelJoinPolicy::All,
            on_failure: ParallelFailurePolicy::FailFast,
            timeout_seconds: None,
            max_concurrency: None,
        };
        let mut config =
            ChainConfig::new("test").with_step(ChainStepConfig::new_parallel("step1", group));
        config.steps[0].retry = Some(RetryPolicy {
            max_retries: 2,
            backoff_ms: 500,
            strategy: RetryBackoffStrategy::Linear,
            jitter_ms: None,
        });
        let errors = config.validate();
        assert!(
            errors
                .iter()
                .any(|e| e.contains("retry") && e.contains("parallel"))
        );
    }

    #[test]
    fn validate_allows_retry_on_provider_step() {
        let config = ChainConfig::new("test")
            .with_step(
                ChainStepConfig::new("step1", "webhook", "notify", serde_json::json!({}))
                    .with_retry(RetryPolicy {
                        max_retries: 3,
                        backoff_ms: 1000,
                        strategy: RetryBackoffStrategy::Exponential,
                        jitter_ms: Some(200),
                    }),
            )
            .with_step(ChainStepConfig::new(
                "step2",
                "webhook",
                "confirm",
                serde_json::json!({}),
            ));
        assert!(config.validate().is_empty());
    }

    #[test]
    fn step_result_backward_compat_deserialize() {
        // Old StepResult without attempt/started_at fields.
        let json = r#"{"step_name":"s1","success":true,"response_body":null,"error":null,"completed_at":"2026-01-01T00:00:00Z"}"#;
        let result: StepResult = serde_json::from_str(json).unwrap();
        assert!(result.attempt.is_none());
        assert!(result.started_at.is_none());
    }

    #[test]
    fn chain_state_backward_compat_deserialize() {
        // Verify that old ChainState JSON without step_attempts/step_history deserializes.
        let json = serde_json::json!({
            "chain_id": "c1",
            "chain_name": "test",
            "origin_action": {
                "id": "a1",
                "namespace": "ns",
                "tenant": "t",
                "provider": "p",
                "action_type": "at",
                "payload": {},
                "created_at": "2026-01-01T00:00:00Z"
            },
            "current_step": 0,
            "total_steps": 1,
            "status": "running",
            "step_results": [null],
            "started_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z",
            "namespace": "ns",
            "tenant": "t"
        });
        let state: ChainState = serde_json::from_value(json).unwrap();
        assert!(state.step_attempts.is_empty());
        assert!(state.step_history.is_empty());
    }
}
