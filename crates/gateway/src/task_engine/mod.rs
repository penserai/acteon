//! A2A Task Engine — Phase 2 of the A2A protocol.
//!
//! Owns the persistence and mutation lifecycle for [`Task`] rows.
//! Every Task lives at a [`KeyKind::A2aTask`] row keyed by
//! `(namespace, tenant, task_id)`. Mutations use the same
//! optimistic-locking pattern as the bus's `cas_update` helper:
//! load-with-version, mutate, `compare_and_swap`, retry on conflict.
//!
//! ## Idempotency
//!
//! A2A clients submit messages with a stable `messageId`. The engine
//! deduplicates by writing a marker at
//! [`KeyKind::A2aMessageDedup`] before applying the message. A
//! re-submission returns the already-committed task without
//! reapplying the mutation.
//!
//! ## Reference-graph validation (graph-bomb defense)
//!
//! A2A `Message`s carry `referenceTaskIds`, so Task A's history can
//! cite Task B, whose history cites Task C, and so on. A malicious or
//! buggy producer could build a cycle (A → B → A) or a pathologically
//! deep / wide graph that exhausts the gateway when traversed.
//!
//! The engine walks the reference graph **at write time** — inside
//! [`TaskEngine::create_task`] and [`TaskEngine::append_history`],
//! before the row is persisted — rather than at read time, so a
//! graph bomb is refused before it ever lands. The walk is bounded
//! three ways: a cycle back to the root is rejected, a path deeper
//! than [`acteon_core::MAX_REFERENCE_DEPTH`] is rejected, and a graph
//! wider than [`MAX_REFERENCE_GRAPH_NODES`] distinct nodes is
//! rejected. See the `check_reference_graph` method.
//!
//! ## Audit integration
//!
//! When an [`AuditStore`] is attached via [`TaskEngine::with_audit`],
//! every successful mutation emits an
//! [`AuditEventKind::A2aTaskTransition`](acteon_audit::AuditEventKind)
//! record — creation, state transition, history append, artifact
//! update, heartbeat, pending-approval stamp, and stale-task reap.
//! The record rides the same [`AuditStore`] the gateway uses, so it
//! inherits hash-chaining and compliance decorators automatically. An
//! audit write failure is logged but never fails the mutation: the
//! task transition is the source of truth. Terminal transitions use a
//! stable receipt ID and are reconciled after an audit-store outage;
//! non-terminal projections remain best-effort.
//!
//! ## Human-in-the-loop pauses
//!
//! [`TaskEngine::pause_for_human`] creates structured-input pauses, while
//! [`TaskEngine::pause_for_authorization`] requires the host's complete
//! verifier binding before creating an authorization pause. Both stamp the
//! matching [`acteon_core::BusApproval`] ID onto `Task.pending_approval_id`.
//! `BusApproval` is the single
//! "waiting on a human" record — the same row type the bus's
//! operator-approval gate uses. The Task transition itself rides the
//! audit integration above.
//!
//! ## Out of scope for this PR (deferred to follow-ups)
//!
//! - **Protocol codecs**: A2A JSON-RPC 2.0 + REST framing lives in
//!   the server layer, not here. The engine speaks pure Rust types.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures::stream::{self, StreamExt, TryStreamExt};
use tracing::{debug, warn};

use acteon_audit::{AuditError, store::AuditStore};
use acteon_core::{
    BusApproval, BusApprovalStatus, BusApprovalValidationError, MAX_REFERENCE_DEPTH, PauseKind,
    Task, TaskArtifactUpdateEvent, TaskAuthorizationRequirement, TaskMessage,
    TaskPushConfigValidationError, TaskState, TaskValidationError,
};
use acteon_state::{CasResult, KeyKind, StateError, StateKey, StateStore};

use crate::audit_helpers::{
    build_task_audit_record, build_task_push_config_audit_record, build_task_terminal_audit_record,
    task_terminal_audit_id,
};
use crate::task_authorization::{TaskAuthorizationVerificationError, TaskAuthorizationVerifier};

/// Max number of CAS retry attempts before declaring contention
/// exhausted. Matches the bus's
/// `crates/server/src/api/bus.rs::MAX_CAS_RETRY_ATTEMPTS`.
pub const MAX_CAS_RETRY_ATTEMPTS: u32 = 8;

/// TTL on A2A `messageId` deduplication markers
/// ([`KeyKind::A2aMessageDedup`]). Without a TTL the dedup keyspace
/// grows unboundedly — a long-running gateway eventually pays linear
/// storage cost in total lifetime traffic.
///
/// 24h is chosen to comfortably exceed any realistic A2A client
/// retry window (clients that haven't given up after a day aren't
/// retrying anyway). After expiry, a *theoretical* very-late retry
/// would re-apply the message rather than dedup. This is the safe
/// failure mode — an erroneous append is recoverable (operator
/// inspects and corrects); a memory leak is not.
pub const MESSAGE_DEDUP_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// Max distinct tasks the reference-graph walker visits before
/// declaring the graph too large. [`MAX_REFERENCE_DEPTH`] bounds how
/// *deep* a reference chain may go; this bounds how *wide* it may fan
/// out. Without it, one task referencing tens of thousands of others
/// (`MAX_REFERENCE_TASK_IDS` × `MAX_HISTORY_LEN`) would force that
/// many state-store reads on every write that touches the graph.
///
/// 256 is generous for legitimate citation (a task cites a handful of
/// prior tasks) and tight enough to refuse a fan-out bomb cheaply.
pub const MAX_REFERENCE_GRAPH_NODES: usize = 256;

/// Max state-store reads issued concurrently while fetching one
/// breadth-first level of the reference graph. The walker fetches a
/// whole level at once; this caps how many of those reads are in
/// flight so a wide (near-abusive) frontier cannot open hundreds of
/// simultaneous connections. Legitimate citation graphs are far
/// narrower than this — they complete in a single batch, so the walk
/// costs O(depth) round-trips rather than O(nodes).
const REFERENCE_GRAPH_FETCH_CONCURRENCY: usize = 32;

/// Current private persistence format for an A2A task row.
const DURABLE_TASK_RECORD_VERSION: u32 = 1;

/// Maximum unacknowledged callback events retained in one task row. The task
/// mutation fails closed at this boundary while any registered callback still
/// needs the oldest event; tasks without callbacks continuously prune through
/// their previous tail.
pub const MAX_DURABLE_TASK_EVENTS: usize = 256;

/// Maximum callback configurations embedded in one Task envelope. Each
/// configuration can carry bounded URL and credential material, so this cap
/// keeps one CAS value bounded across every state backend.
pub const MAX_DURABLE_TASK_CALLBACKS: usize = 64;

/// Maximum dead-lettered callback events retained inside one Task envelope.
pub const MAX_DURABLE_TASK_DEAD_LETTERS: usize = 64;

/// Upper bound for one callback delivery lease. Workers renew by claiming
/// again only after expiry; keeping leases short bounds takeover latency.
pub const MAX_TASK_PUSH_LEASE: Duration = Duration::from_secs(5 * 60);

mod challenges;
mod lifecycle;
mod push;
mod records;

#[cfg(test)]
mod tests;

use records::DurableTaskRecord;
pub(crate) use records::decode_persisted_task;
#[cfg(test)]
use records::{DurableTaskCallback, task_message_digest};
pub use records::{
    PushDeadLetterResolution, TaskPushDeliveryClaim, TaskPushReadyHint,
    project_task_artifact_push_payload, project_task_status_push_payload,
};

/// Tenant scoping for a Task. Mirrors the
/// `(namespace, tenant)` pair used by every other bus primitive so
/// the state-store key derivation is mechanical.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskScope {
    pub namespace: String,
    pub tenant: String,
}

impl TaskScope {
    /// Construct a scope.
    #[must_use]
    pub fn new(namespace: impl Into<String>, tenant: impl Into<String>) -> Self {
        Self {
            namespace: namespace.into(),
            tenant: tenant.into(),
        }
    }

    pub(crate) fn task_key(&self, task_id: &str) -> StateKey {
        StateKey::new(
            self.namespace.clone(),
            self.tenant.clone(),
            KeyKind::A2aTask,
            task_id.to_string(),
        )
    }

    fn push_ready_key(&self, task_id: &str) -> StateKey {
        StateKey::new(
            self.namespace.clone(),
            self.tenant.clone(),
            KeyKind::A2aPushReady,
            task_id.to_string(),
        )
    }

    fn legacy_push_config_key(&self, task_id: &str, config_id: &str) -> StateKey {
        StateKey::new(
            self.namespace.clone(),
            self.tenant.clone(),
            KeyKind::A2aTaskPushConfig,
            format!("{task_id}:{config_id}"),
        )
    }

    fn dedup_key(&self, message_id: &str) -> StateKey {
        StateKey::new(
            self.namespace.clone(),
            self.tenant.clone(),
            KeyKind::A2aMessageDedup,
            message_id.to_string(),
        )
    }
}

/// A2A Task lifecycle manager.
///
/// Stateless wrt the in-memory cache — every operation hits the
/// state store. Tasks are not on the same per-request hot path as
/// agents/groups; persistence reads are the source of truth.
#[derive(Clone)]
pub struct TaskEngine {
    legacy_only: bool,
    state: Arc<dyn StateStore>,
    clock: Arc<dyn acteon_time::Clock>,
    /// Optional audit sink. When set, every successful mutation emits
    /// an A2A task-transition record. `None` disables audit emission
    /// entirely (the engine still functions; transitions just aren't
    /// projected into the audit trail).
    audit: Option<Arc<dyn AuditStore>>,
    /// Optional SSE event broadcast sender. When set, every successful
    /// mutation emits a [`StreamEvent`] with the Task-specific event
    /// type, so an A2A streaming subscriber (e.g. `tasks/resubscribe`)
    /// observes the change. `None` disables stream emission — the
    /// engine still functions; transitions just don't surface to SSE
    /// consumers.
    stream_tx: Option<tokio::sync::broadcast::Sender<acteon_core::StreamEvent>>,
}

impl std::fmt::Debug for TaskEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskEngine").finish_non_exhaustive()
    }
}

impl TaskEngine {
    /// Construct a Task Engine backed by the given state store, with
    /// audit emission disabled. Use [`TaskEngine::with_audit`] to
    /// attach an audit sink.
    #[must_use]
    pub fn new(state: Arc<dyn StateStore>) -> Self {
        Self {
            state,
            clock: Arc::new(acteon_time::SystemClock::default()),
            audit: None,
            stream_tx: None,
            legacy_only: false,
        }
    }

    async fn sync_push_ready_hint(
        &self,
        record: &DurableTaskRecord,
    ) -> Result<Option<TaskPushReadyHint>, TaskEngineError> {
        let scope = TaskScope::new(&record.task.namespace, &record.task.tenant);
        let key = scope.push_ready_key(&record.task.id);
        let hint = record.ready_hint();
        if let Some(hint) = &hint {
            self.state
                .set(&key, &serde_json::to_string(hint)?, None)
                .await?;
        } else {
            self.state.delete(&key).await?;
        }
        Ok(hint)
    }

    async fn sync_push_ready_hint_best_effort(&self, record: &DurableTaskRecord) {
        if let Err(error) = self.sync_push_ready_hint(record).await {
            warn!(
                %error,
                task_id = %record.task.id,
                "A2A callback ready-index update deferred to repair"
            );
        }
    }

    /// Rebuild one Task's callback-ready hint from its authoritative envelope.
    /// Workers call this while walking bounded Task pages, so a missed hint
    /// write can delay work only until the next repair pass.
    pub async fn repair_push_ready_hint(
        &self,
        scope: &TaskScope,
        task_id: &str,
    ) -> Result<Option<TaskPushReadyHint>, TaskEngineError> {
        let Some(raw) = self.state.get(&scope.task_key(task_id)).await? else {
            self.state.delete(&scope.push_ready_key(task_id)).await?;
            return Ok(None);
        };
        let record = DurableTaskRecord::decode(&raw)?;
        if record.task.namespace != scope.namespace
            || record.task.tenant != scope.tenant
            || record.task.id != task_id
        {
            return Err(TaskEngineError::InvalidDurableRecord(
                "A2A Task row identity does not match its ready-index repair key".into(),
            ));
        }
        self.sync_push_ready_hint(&record).await
    }

    /// Restrict a tenant-level legacy protocol adapter to legacy tasks. Governed
    /// services require their own original-requester authorization and lifecycle.
    #[must_use]
    pub fn with_legacy_task_access(mut self) -> Self {
        self.legacy_only = true;
        self
    }

    async fn hidden_governed_task(
        &self,
        scope: &TaskScope,
        id: &str,
    ) -> Result<bool, TaskEngineError> {
        Ok(self.legacy_only
            && crate::agent_runtime::is_governed_agent_task(
                self.state.as_ref(),
                &scope.namespace,
                &scope.tenant,
                id,
            )
            .await?)
    }

    /// Use the same clock as the gateway and state store.
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn acteon_time::Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Clock for task construction and bridge retry waits.
    #[must_use]
    pub fn clock(&self) -> Arc<dyn acteon_time::Clock> {
        Arc::clone(&self.clock)
    }

    /// Attach an audit sink so every successful mutation emits an A2A
    /// task-transition record. Pass the same (compliance-decorated)
    /// [`AuditStore`] the gateway uses so task records share the
    /// hash chain with action records.
    #[must_use]
    pub fn with_audit(mut self, audit: Arc<dyn AuditStore>) -> Self {
        self.audit = Some(audit);
        self
    }

    /// Attach an SSE event broadcast sender so every successful
    /// mutation emits an A2A Task stream event. Pass the same channel
    /// the gateway uses (`Gateway::stream_tx()`) so SSE subscribers
    /// share one bus with the rest of the system.
    #[must_use]
    pub fn with_stream_tx(
        mut self,
        tx: tokio::sync::broadcast::Sender<acteon_core::StreamEvent>,
    ) -> Self {
        self.stream_tx = Some(tx);
        self
    }

    /// Emit a best-effort A2A Task stream event. `broadcast::send`
    /// returns `Err` only when there are no subscribers — that's a
    /// no-op for us, never an error to surface. The event carries
    /// `action_type = "a2a.task"` so SSE filtering can route by type;
    /// `action_id` is the task id so a per-task subscriber filters
    /// precisely.
    fn emit_stream(
        &self,
        namespace: &str,
        tenant: &str,
        task_id: &str,
        event_type: acteon_core::StreamEventType,
    ) {
        if let Some(tx) = &self.stream_tx {
            let evt = acteon_core::StreamEvent {
                id: uuid::Uuid::now_v7().to_string(),
                timestamp: self.clock.now(),
                event_type,
                namespace: namespace.to_string(),
                tenant: tenant.to_string(),
                action_type: Some("a2a.task".to_string()),
                action_id: Some(task_id.to_string()),
            };
            let _ = tx.send(evt);
        }
    }

    /// Emit an A2A task-transition audit record. A write failure is logged,
    /// never propagated — the persisted task is the source of truth and must
    /// not be rolled back over an audit miss. Terminal transitions use a
    /// stable receipt so reconciliation can finish a missed audit later.
    async fn emit_audit(&self, task: &Task, operation: &str, from_state: Option<TaskState>) {
        let Some(audit) = &self.audit else {
            return;
        };
        let terminal_transition =
            from_state.is_some_and(|from| !from.is_terminal() && task.status.state.is_terminal());
        if terminal_transition {
            let record = build_task_terminal_audit_record(
                task,
                operation,
                from_state,
                task.status.timestamp,
            );
            match audit.get_by_id(&record.id).await {
                Ok(Some(_)) => {}
                Ok(None) => {
                    if let Err(error) = audit.record(record).await {
                        warn!(
                            %error,
                            task_id = %task.id,
                            operation,
                            "terminal A2A task audit retained for recovery"
                        );
                    }
                }
                Err(error) => {
                    warn!(
                        %error,
                        task_id = %task.id,
                        operation,
                        "terminal A2A task audit receipt check failed"
                    );
                }
            }
        } else {
            let record =
                build_task_audit_record(task, operation, from_state, self.clock.now(), None);
            if let Err(error) = audit.record(record).await {
                warn!(
                    %error,
                    task_id = %task.id,
                    operation,
                    "A2A task audit write failed"
                );
            }
        }
    }

    /// Emit credential-free evidence for a callback configuration mutation.
    /// Audit failure cannot roll back the already-committed Task CAS.
    async fn emit_push_config_audit(&self, task: &Task, operation: &str, config_id: &str) {
        let Some(audit) = &self.audit else {
            return;
        };
        let record =
            build_task_push_config_audit_record(task, operation, config_id, self.clock.now());
        if let Err(error) = audit.record(record).await {
            warn!(
                %error,
                task_id = %task.id,
                config_id,
                operation,
                "A2A push-config audit write failed"
            );
        }
    }

    /// Replay terminal task audits whose stable receipt is absent.
    ///
    /// The task row is authoritative: once a task has reached a terminal
    /// state, its status timestamp and final state are sufficient to recreate
    /// the audit record after an unavailable audit backend or restart. A
    /// successful receipt is never duplicated because the audit ID is stable.
    pub(crate) async fn reconcile_terminal_audit_key(
        &self,
        canonical: &str,
    ) -> Result<bool, TaskEngineError> {
        let Some(audit) = &self.audit else {
            return Ok(false);
        };
        let parts: Vec<_> = canonical.splitn(4, ':').collect();
        if parts.len() != 4 || parts[2] != KeyKind::A2aTask.as_str() {
            return Err(TaskEngineError::InvalidDurableRecord(
                "invalid audit discovery key".into(),
            ));
        }
        let key = TaskScope::new(parts[0], parts[1]).task_key(parts[3]);
        let Some(raw) = self.state.get(&key).await? else {
            return Ok(false);
        };
        let task = decode_persisted_task(&raw)?;
        if task.namespace != parts[0] || task.tenant != parts[1] || task.id != parts[3] {
            return Err(TaskEngineError::InvalidDurableRecord(
                "task audit identity mismatch".into(),
            ));
        }
        if !task.status.state.is_terminal()
            || audit
                .get_by_id(&task_terminal_audit_id(&task))
                .await?
                .is_some()
        {
            return Ok(false);
        }
        audit
            .record(build_task_terminal_audit_record(
                &task,
                "terminal_recovery",
                None,
                task.status.timestamp,
            ))
            .await?;
        Ok(true)
    }

    /// Test-only whole-population harness; production recovery pages its keys.
    #[cfg(test)]
    async fn reconcile_terminal_audits(&self) -> Result<usize, TaskEngineError> {
        let mut replayed = 0;
        for (key, _) in self.state.scan_keys_by_kind(KeyKind::A2aTask).await? {
            replayed += usize::from(self.reconcile_terminal_audit_key(&key).await?);
        }
        Ok(replayed)
    }

    /// Atomically read-modify-write the task at `key` via CAS retry.
    /// The closure is reapplied on each retry against a fresh copy.
    ///
    /// On commit, emits an audit record tagged with `operation` and
    /// the task's pre-mutation state, so the audit trail captures the
    /// `from → to` transition rather than only the resulting state.
    async fn cas_mutate<F>(
        &self,
        key: &StateKey,
        task_id: &str,
        operation: &str,
        artifact_event: Option<(String, bool)>,
        mut mutate: F,
    ) -> Result<Task, TaskEngineError>
    where
        F: FnMut(&mut Task, DateTime<Utc>) -> Result<(), TaskValidationError>,
    {
        let status_event_id = uuid::Uuid::now_v7().to_string();
        let artifact_event_id = uuid::Uuid::now_v7().to_string();
        for _ in 0..MAX_CAS_RETRY_ATTEMPTS {
            if self
                .hidden_governed_task(
                    &TaskScope::new(key.namespace.as_str(), key.tenant.as_str()),
                    task_id,
                )
                .await?
            {
                return Err(TaskEngineError::NotFound(task_id.into()));
            }
            let Some((raw, version)) = self.state.get_versioned(key).await? else {
                return Err(TaskEngineError::NotFound(task_id.to_string()));
            };
            let mut record = DurableTaskRecord::decode(&raw)?;
            let task = &mut record.task;
            let from_state = task.status.state;
            let artifact_before = artifact_event
                .as_ref()
                .and_then(|(artifact_id, _)| {
                    task.artifacts
                        .iter()
                        .find(|artifact| artifact.artifact_id == *artifact_id)
                })
                .map(serde_json::to_value)
                .transpose()?;
            let now = self.clock.now();
            mutate(task, now)?;
            task.updated_at = now;
            let task = record.task.clone();
            if let Some((artifact_id, last_chunk)) = &artifact_event {
                let artifact_after = task
                    .artifacts
                    .iter()
                    .find(|artifact| artifact.artifact_id == *artifact_id)
                    .map(serde_json::to_value)
                    .transpose()?;
                if artifact_before != artifact_after {
                    let payload =
                        project_task_artifact_push_payload(&task, artifact_id, *last_chunk)?;
                    record
                        .delivery
                        .append(artifact_event_id.clone(), now, payload)?;
                }
            }
            if from_state != task.status.state {
                record.delivery.append(
                    status_event_id.clone(),
                    now,
                    project_task_status_push_payload(&task, task.status.state, now)?,
                )?;
            }
            let payload = record.encode()?;
            match self
                .state
                .compare_and_swap(key, version, &payload, None)
                .await?
            {
                CasResult::Ok => {
                    if !record.delivery.callbacks.is_empty() {
                        self.sync_push_ready_hint_best_effort(&record).await;
                    }
                    debug!(task_id = %task_id, state = ?task.status.state, "task mutated");
                    self.emit_audit(&task, operation, Some(from_state)).await;
                    return Ok(task.clone());
                }
                CasResult::Conflict { .. } => {
                    // Lost the race; re-read and re-apply.
                }
            }
        }
        Err(TaskEngineError::CasExhausted(task_id.to_string()))
    }

    /// Read-only probe: has this `messageId` already been recorded as
    /// applied? Unlike `dedup_message`, this does **not** write the
    /// marker — it only reads it. `append_history` uses the probe to
    /// short-circuit a retry of an already-applied message before the
    /// reference-graph walk, without claiming a marker for a message
    /// that may yet be rejected by that walk.
    async fn message_already_applied(
        &self,
        scope: &TaskScope,
        message_id: &str,
    ) -> Result<bool, TaskEngineError> {
        let key = scope.dedup_key(message_id);
        Ok(self.state.get(&key).await?.is_some())
    }

    /// Mark a `messageId` as seen. Returns `true` if the marker
    /// already existed (i.e. duplicate), `false` if newly inserted.
    ///
    /// Markers are stored with [`MESSAGE_DEDUP_TTL`] so the dedup
    /// keyspace doesn't grow without bound. See the constant's docs
    /// for the late-retry trade-off.
    async fn dedup_message(
        &self,
        scope: &TaskScope,
        message_id: &str,
    ) -> Result<bool, TaskEngineError> {
        let key = scope.dedup_key(message_id);
        let now = self.clock.now().timestamp_millis().to_string();
        let inserted = self
            .state
            .check_and_set(&key, &now, Some(MESSAGE_DEDUP_TTL))
            .await?;
        Ok(!inserted)
    }

    /// Breadth-first walk of the Task → Task reference graph rooted at
    /// `root_task_id` (the task being written), starting from
    /// `seed_refs` — the `referenceTaskIds` the pending write
    /// introduces. Rejects three classes of abuse:
    ///
    /// - a path that loops back to `root_task_id`
    ///   ([`TaskEngineError::ReferenceCycle`]),
    /// - a path deeper than [`MAX_REFERENCE_DEPTH`] hops
    ///   ([`TaskEngineError::ReferenceDepthExceeded`]),
    /// - a graph wider than [`MAX_REFERENCE_GRAPH_NODES`] distinct
    ///   referenced tasks ([`TaskEngineError::ReferenceGraphTooLarge`]).
    ///
    /// References to tasks absent from the scope are treated as dead
    /// ends, not errors: a cited task may have been deleted, or may
    /// live in another system. Only structural abuse is refused.
    ///
    /// A pre-existing cycle that does *not* pass through the root is
    /// traversed safely (the visited set prevents re-expansion) and
    /// not re-flagged — this check rejects only what the current
    /// write would introduce.
    ///
    /// Cost: each BFS level's tasks are fetched concurrently with
    /// bounded parallelism, and out-edges are read straight from each
    /// task's history — an id is cloned only when it is a genuinely
    /// new node for the next frontier, never once per reference
    /// entry. The walk therefore allocates O(distinct nodes), not
    /// O(history length × nodes).
    ///
    /// Concurrency boundary: the walk and the subsequent commit are
    /// not one transaction — each Task row has its own CAS and there
    /// is no cross-row lock. Two writers that concurrently add edges
    /// forming a cycle only *together* can each pass their own walk
    /// and both commit. This residual race is accepted; closing it
    /// would need a graph-wide write lock, unjustified for a
    /// structural-abuse guard. Write-time validation is thus
    /// best-effort, not a proof: nothing traverses the reference
    /// graph transitively today (`get_task` is a single-row read,
    /// `list_tasks` a flat scan), so a residual cycle is currently
    /// inert — but any future consumer that walks the graph
    /// transitively MUST carry its own visited set and depth bound
    /// rather than trust this check.
    async fn check_reference_graph(
        &self,
        scope: &TaskScope,
        root_task_id: &str,
        seed_refs: &[&str],
    ) -> Result<(), TaskEngineError> {
        // Initial frontier: the distinct seed references. Deduping
        // before cloning keeps a write whose own history repeats one
        // citation thousands of times from cloning thousands of ids.
        let mut frontier: HashSet<String> = HashSet::new();
        for &r in seed_refs {
            if !frontier.contains(r) {
                frontier.insert(r.to_string());
            }
        }

        // `visited` holds every referenced task already expanded. The
        // root is deliberately never inserted: a reference reaching
        // the root is a cycle and must hit the `tid == root` check
        // below, not be silently dropped as "already visited".
        let mut visited: HashSet<String> = HashSet::new();
        let mut depth = 1usize;

        while !frontier.is_empty() {
            if depth > MAX_REFERENCE_DEPTH {
                return Err(TaskEngineError::ReferenceDepthExceeded {
                    task_id: root_task_id.to_string(),
                });
            }
            // A reference back to the root closes a cycle.
            for tid in &frontier {
                if tid.as_str() == root_task_id {
                    return Err(TaskEngineError::ReferenceCycle {
                        task_id: root_task_id.to_string(),
                    });
                }
            }
            // Each level's frontier is distinct and disjoint from
            // every prior level (the expansion below filters on
            // `visited`), so `visited.len() + frontier.len()` is the
            // exact post-visit node count. Check the fan-out budget
            // before spending any I/O on this level.
            if visited.len() + frontier.len() > MAX_REFERENCE_GRAPH_NODES {
                return Err(TaskEngineError::ReferenceGraphTooLarge {
                    task_id: root_task_id.to_string(),
                });
            }
            // Fetch the whole level concurrently, bounded so a wide
            // frontier cannot open hundreds of simultaneous reads.
            let mut reads = Vec::with_capacity(frontier.len());
            for tid in &frontier {
                let tid = tid.clone();
                reads.push(async move { self.get_task(scope, &tid).await });
            }
            let fetched: Vec<Option<Task>> = stream::iter(reads)
                .buffer_unordered(REFERENCE_GRAPH_FETCH_CONCURRENCY)
                .try_collect()
                .await?;
            // This level is now visited; move (do not clone) its ids.
            visited.extend(frontier);
            // Expand: union the out-edges of every fetched task,
            // reading history directly. Clone an id only when it is a
            // genuinely new node — never once per reference entry.
            // References to absent tasks are dead ends, not errors.
            let mut next: HashSet<String> = HashSet::new();
            for task in fetched.into_iter().flatten() {
                for message in &task.history {
                    for r in &message.reference_task_ids {
                        if !visited.contains(r) && !next.contains(r) {
                            next.insert(r.clone());
                        }
                    }
                }
            }
            frontier = next;
            depth += 1;
        }
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TaskEngineError {
    #[error("task '{0}' already exists")]
    AlreadyExists(String),
    #[error("task '{0}' not found")]
    NotFound(String),
    #[error("state error: {0}")]
    State(#[from] StateError),
    #[error("audit error: {0}")]
    Audit(#[from] AuditError),
    #[error("validation error: {0}")]
    Validation(#[from] TaskValidationError),
    #[error("serde error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("unsupported durable task record version {0}")]
    UnsupportedRecordVersion(u32),
    #[error("invalid durable task record: {0}")]
    InvalidDurableRecord(String),
    #[error("durable task delivery log is full; callback acknowledgement is required")]
    DeliveryLogFull,
    #[error("push configuration identity does not match its task scope")]
    PushConfigIdentityMismatch,
    #[error("push configuration '{0}' already exists in the initial task envelope")]
    PushConfigAlreadyExists(String),
    #[error("task callback configuration capacity is limited to {MAX_DURABLE_TASK_CALLBACKS}")]
    PushConfigCapacityExceeded,
    #[error("push configuration '{0}' was not found")]
    PushConfigNotFound(String),
    #[error("push configuration cannot be updated while delivery is in flight")]
    PushConfigDeliveryInFlight,
    #[error("push delivery worker id is invalid")]
    InvalidPushWorkerId,
    #[error("push delivery lease duration must be between 1ns and 5 minutes")]
    InvalidPushLeaseDuration,
    #[error("push delivery retry time must not be in the past")]
    InvalidPushRetryTime,
    #[error("push delivery lease was lost or replaced")]
    PushDeliveryLeaseLost,
    #[error("push delivery sequence is exhausted")]
    PushDeliverySequenceExhausted,
    #[error("push delivery attempt counter is exhausted")]
    PushDeliveryAttemptExhausted,
    #[error("task callback dead-letter capacity is exhausted")]
    PushDeadLetterCapacityExceeded,
    #[error("task callback dead letter '{0}' was not found")]
    PushDeadLetterNotFound(String),
    #[error("push configuration validation failed: {0}")]
    PushConfigValidation(#[from] TaskPushConfigValidationError),
    #[error("CAS contention exceeded {MAX_CAS_RETRY_ATTEMPTS} retries for task '{0}'")]
    CasExhausted(String),
    #[error("reference graph for task '{task_id}' contains a cycle back to itself")]
    ReferenceCycle { task_id: String },
    #[error(
        "reference graph for task '{task_id}' is deeper than the {MAX_REFERENCE_DEPTH}-hop limit"
    )]
    ReferenceDepthExceeded { task_id: String },
    #[error(
        "reference graph for task '{task_id}' exceeds the {MAX_REFERENCE_GRAPH_NODES}-node budget"
    )]
    ReferenceGraphTooLarge { task_id: String },
    #[error(
        "pause kind {0:?} is not a task-pause kind — pause_for_human needs UserAuth or UserInput"
    )]
    InvalidPauseKind(PauseKind),
    #[error("approval row for the pause is invalid: {0}")]
    Approval(#[from] BusApprovalValidationError),
    #[error("generated approval id '{0}' collided with an existing row")]
    ApprovalConflict(String),
    #[error("task challenge '{0}' not found")]
    ChallengeNotFound(String),
    #[error("challenge '{approval_id}' is not the active challenge for task '{task_id}'")]
    ChallengeMismatch {
        task_id: String,
        approval_id: String,
    },
    #[error("challenge '{approval_id}' has kind {actual:?}; structured input requires UserInput")]
    ChallengeKind {
        approval_id: String,
        actual: PauseKind,
    },
    #[error("challenge '{approval_id}' is closed with status {status:?}")]
    ChallengeClosed {
        approval_id: String,
        status: BusApprovalStatus,
    },
    #[error("challenge '{0}' expired before it was claimed")]
    ChallengeExpired(String),
    #[error("challenge '{0}' was already claimed by a different response")]
    ChallengeResponseConflict(String),
    #[error("challenge response taskId must match the task being resumed")]
    ChallengeResponseTaskMismatch,
    #[error("challenge response contextId must exactly match the paused task")]
    ChallengeResponseContextMismatch,
    #[error("challenge response must have role 'user'")]
    ChallengeResponseRole,
    #[error("authorization challenge '{0}' has no host-owned verifier binding")]
    AuthorizationChallengeUnbound(String),
    #[error("UserAuth pauses require a host-owned authorization requirement")]
    AuthorizationRequirementRequired,
    #[error(
        "authorization challenge requires verifier '{expected_id}' revision {expected_revision}"
    )]
    AuthorizationVerifierMismatch {
        expected_id: String,
        expected_revision: u64,
    },
    #[error("authorization verifier evidence is not currently valid")]
    AuthorizationEvidenceExpired,
    #[error("authorization challenge '{0}' was claimed by a different verifier decision")]
    AuthorizationDecisionConflict(String),
    #[error("authorization verification failed: {0}")]
    AuthorizationVerification(#[from] TaskAuthorizationVerificationError),
    #[error("CAS contention exceeded {MAX_CAS_RETRY_ATTEMPTS} retries for challenge '{0}'")]
    ChallengeCasExhausted(String),
}

// `PartialEq` for testing assertions. Stringly-compared so error
// variants with non-Eq inner types (StateError, serde_json::Error)
// still work.
impl PartialEq for TaskEngineError {
    fn eq(&self, other: &Self) -> bool {
        self.to_string() == other.to_string()
    }
}

// ---------------------------------------------------------------------
// Convenience: a small wrapper that keeps the (namespace, tenant)
// pair alongside the engine for handler code that has a stable scope
// for many calls. Optional sugar; the bare engine is the contract.
// ---------------------------------------------------------------------

/// A [`TaskEngine`] pre-bound to a [`TaskScope`]. Useful for API
/// handlers that derive scope once from the caller identity and then
/// dispatch many engine calls.
#[derive(Clone, Debug)]
pub struct ScopedTaskEngine {
    engine: TaskEngine,
    scope: TaskScope,
}

impl ScopedTaskEngine {
    /// Bind a Task Engine to a scope.
    #[must_use]
    pub fn new(engine: TaskEngine, scope: TaskScope) -> Self {
        Self { engine, scope }
    }

    /// Underlying engine reference.
    #[must_use]
    pub fn engine(&self) -> &TaskEngine {
        &self.engine
    }

    /// Bound scope.
    #[must_use]
    pub fn scope(&self) -> &TaskScope {
        &self.scope
    }

    pub async fn create(&self, task: Task) -> Result<Task, TaskEngineError> {
        self.engine.create_task(task).await
    }

    pub async fn get(&self, task_id: &str) -> Result<Option<Task>, TaskEngineError> {
        self.engine.get_task(&self.scope, task_id).await
    }

    pub async fn list(&self) -> Result<Vec<Task>, TaskEngineError> {
        self.engine.list_tasks(&self.scope).await
    }

    pub async fn transition(
        &self,
        task_id: &str,
        next: TaskState,
        message: Option<TaskMessage>,
    ) -> Result<Task, TaskEngineError> {
        self.engine
            .transition_task(&self.scope, task_id, next, message)
            .await
    }

    pub async fn resolve_authorization(
        &self,
        task_id: &str,
        approval_id: &str,
        verifier: &dyn TaskAuthorizationVerifier,
    ) -> Result<(Task, BusApproval), TaskEngineError> {
        self.engine
            .resolve_authorization(&self.scope, task_id, approval_id, verifier)
            .await
    }

    pub async fn append_history(
        &self,
        task_id: &str,
        message: TaskMessage,
    ) -> Result<Task, TaskEngineError> {
        self.engine
            .append_history(&self.scope, task_id, message)
            .await
    }

    pub async fn apply_artifact_update(
        &self,
        event: TaskArtifactUpdateEvent,
    ) -> Result<Task, TaskEngineError> {
        self.engine.apply_artifact_update(&self.scope, event).await
    }

    pub async fn pause_for_human(
        &self,
        task_id: &str,
        kind: PauseKind,
        reason: Option<String>,
        ttl: Option<Duration>,
    ) -> Result<(Task, BusApproval), TaskEngineError> {
        self.engine
            .pause_for_human(&self.scope, task_id, kind, reason, ttl)
            .await
    }

    pub async fn pause_for_authorization(
        &self,
        task_id: &str,
        requirement: TaskAuthorizationRequirement,
        reason: Option<String>,
        ttl: Option<Duration>,
    ) -> Result<(Task, BusApproval), TaskEngineError> {
        self.engine
            .pause_for_authorization(&self.scope, task_id, requirement, reason, ttl)
            .await
    }

    pub async fn resolve_input(
        &self,
        task_id: &str,
        approval_id: &str,
        message: TaskMessage,
        decided_by: impl Into<String>,
    ) -> Result<(Task, BusApproval), TaskEngineError> {
        self.engine
            .resolve_input(&self.scope, task_id, approval_id, message, decided_by)
            .await
    }

    pub async fn link_to_chain(
        &self,
        task_id: &str,
        chain_id: Option<String>,
    ) -> Result<Task, TaskEngineError> {
        self.engine
            .link_to_chain(&self.scope, task_id, chain_id)
            .await
    }
}
