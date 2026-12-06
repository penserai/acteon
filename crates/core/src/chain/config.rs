use super::*;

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

pub(super) fn default_chain_version() -> u64 {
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
