use super::*;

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
