//! Checkpoint-based workflow engine.
//!
//! Workflow code runs on external workers (via the worker task queue); the
//! gateway persists execution state, records checkpoints, schedules durable
//! timers, buffers/delivers signals, and enqueues continuation tasks. See
//! [`acteon_core::workflow`] for the execution model.
//!
//! Locking: every mutation of one execution happens under the distributed
//! lock `workflow:{execution_id}`. Cross-execution effects (notifying a
//! parent of a child result, cancelling children on parent close) are
//! deferred until the local lock is released, so parent/child lock pairs
//! are never held simultaneously.

mod recovery;

use std::collections::HashMap;
use std::time::Duration;

use tracing::{debug, warn};

use acteon_core::{
    CHILD_RESULT_SIGNAL_PREFIX, ExecutionEventType, ParentClosePolicy, WORKFLOW_TASK_ACTION_TYPE,
    WorkerTask, WorkerTaskStatus, WorkflowAwait, WorkflowCheckpoint, WorkflowChildRef,
    WorkflowDirective, WorkflowExecution, WorkflowStatus,
};
use acteon_state::{CasResult, KeyKind, StateKey};

use crate::error::GatewayError;
use crate::gateway::Gateway;

/// State-store kind for workflow execution records.
pub(crate) const WORKFLOW_EXEC_KIND: &str = "workflow_exec";
pub(crate) const WORKFLOW_LISTING_KIND: &str = "workflow_listing";
/// State-store kind for due workflow timers (value = fire time in ms).
const WORKFLOW_TIMER_KIND: &str = "workflow_timer";

/// Maximum delivery attempts for workflow continuation tasks.
const WORKFLOW_TASK_MAX_ATTEMPTS: u32 = 3;
/// TTL for terminal workflow execution records.
const COMPLETED_WORKFLOW_TTL: Duration = Duration::from_hours(168);

/// Filters for listing workflow executions.
#[derive(Debug, Default, Clone)]
pub struct WorkflowFilter {
    /// Only executions of this workflow.
    pub workflow: Option<String>,
    /// Only executions in this status.
    pub status: Option<WorkflowStatus>,
    /// Maximum number of executions to return (default 200).
    pub limit: Option<usize>,
    /// Opaque continuation returned by the preceding page.
    pub cursor: Option<String>,
}

#[derive(Debug, Clone)]
pub struct WorkflowPage {
    pub executions: Vec<WorkflowExecution>,
    pub next_cursor: Option<String>,
    pub examined: usize,
}

const MAX_WORKFLOW_QUERY_LIMIT: usize = 200;
const MAX_WORKFLOW_QUERY_EXAMINED: usize = 1_000;

/// Cross-execution effects applied after releasing the local lock.
enum FollowUp {
    /// Deliver a child-result signal to the parent execution.
    NotifyParent {
        parent_id: String,
        child_id: String,
        payload: serde_json::Value,
    },
    /// Cancel a child execution (parent-close policy).
    CancelChild { child_id: String },
}

fn exec_key(namespace: &str, tenant: &str, execution_id: &str) -> StateKey {
    StateKey::new(
        namespace,
        tenant,
        KeyKind::Custom(WORKFLOW_EXEC_KIND.into()),
        execution_id,
    )
}

fn timer_key(namespace: &str, tenant: &str, execution_id: &str) -> StateKey {
    StateKey::new(
        namespace,
        tenant,
        KeyKind::Custom(WORKFLOW_TIMER_KIND.into()),
        execution_id,
    )
}

impl Gateway {
    fn workflow_listing_key(exec: &WorkflowExecution) -> StateKey {
        let rank =
            u64::try_from(i128::from(i64::MAX) - i128::from(exec.created_at.timestamp_millis()))
                .expect("the full signed timestamp range maps into u64");
        StateKey::new(
            exec.namespace.as_str(),
            exec.tenant.as_str(),
            KeyKind::Custom(WORKFLOW_LISTING_KIND.into()),
            format!("{rank:020}:{}", exec.execution_id),
        )
    }

    pub(crate) async fn repair_workflow_listing_index(
        &self,
        exec: &WorkflowExecution,
    ) -> Result<(), GatewayError> {
        let ttl = exec
            .history_retention
            .as_ref()
            .filter(|marker| marker.applied)
            .map(|marker| crate::execution::retention::remaining(marker, self.clock.now()));
        self.state
            .set(
                &Self::workflow_listing_key(exec),
                exec.execution_id.as_str(),
                ttl,
            )
            .await?;
        Ok(())
    }

    /// Start a new workflow execution and enqueue its first continuation
    /// task on the worker queue.
    pub async fn start_workflow(
        &self,
        namespace: &str,
        tenant: &str,
        workflow: &str,
        queue: &str,
        input: serde_json::Value,
        search_attributes: HashMap<String, serde_json::Value>,
    ) -> Result<WorkflowExecution, GatewayError> {
        self.start_workflow_inner(
            namespace,
            tenant,
            workflow,
            queue,
            input,
            search_attributes,
            None,
        )
        .await
    }

    /// Start with an independently authenticated/captured root context. This
    /// verifies provenance and accepted ceilings, not current effect permits.
    #[allow(clippy::too_many_arguments)]
    pub async fn start_workflow_with_context(
        &self,
        namespace: &str,
        tenant: &str,
        workflow: &str,
        queue: &str,
        input: serde_json::Value,
        search_attributes: HashMap<String, serde_json::Value>,
        context: &acteon_governance::context::VerifiedExecutionContext,
    ) -> Result<WorkflowExecution, GatewayError> {
        self.start_workflow_inner(
            namespace,
            tenant,
            workflow,
            queue,
            input,
            search_attributes,
            Some(context),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn start_workflow_inner(
        &self,
        namespace: &str,
        tenant: &str,
        workflow: &str,
        queue: &str,
        input: serde_json::Value,
        search_attributes: HashMap<String, serde_json::Value>,
        context: Option<&acteon_governance::context::VerifiedExecutionContext>,
    ) -> Result<WorkflowExecution, GatewayError> {
        if workflow.is_empty() || queue.is_empty() {
            return Err(GatewayError::TaskQueue(
                "workflow and queue names must not be empty".into(),
            ));
        }
        let mut exec = WorkflowExecution::new_at(
            namespace,
            tenant,
            workflow,
            queue,
            input.clone(),
            self.clock.now(),
        );
        exec.search_attributes = search_attributes;
        if let Some(context) = context {
            exec.execution_id = context.execution_id().to_string();
            exec.execution_context = Some(
                context
                    .reference()
                    .map_err(|e| GatewayError::TaskQueue(e.to_string()))?,
            );
        }
        self.verify_workflow_context(&exec).await?;

        // Create-only persistence prevents repeated use of a captured root ID
        // from resetting an existing workflow or creating duplicate history.
        let task = self.build_continuation_task(&exec);
        exec.current_task_id = Some(task.task_id.clone());
        self.persist_workflow(&mut exec).await?;
        self.initialize_execution_history(&exec.namespace, &exec.tenant, &exec.execution_id)
            .await?;

        self.append_execution_history(
            namespace,
            tenant,
            &exec.execution_id,
            ExecutionEventType::ExecutionStarted {
                name: workflow.to_owned(),
                version: 1,
                input,
            },
            None,
        )
        .await;

        // Persist the execution BEFORE the task becomes pollable: a fast
        // worker settling the first continuation must find the record. A
        // publication failure leaves the chosen task ID available for repair.
        self.enqueue_worker_task(task).await?;
        debug!(
            execution_id = %exec.execution_id,
            workflow = %workflow,
            queue = %queue,
            "workflow execution started"
        );
        Ok(exec)
    }

    /// Start a child workflow from a parent execution, idempotently keyed by
    /// `checkpoint`. Returns the child execution ID (the recorded one when
    /// the checkpoint already exists).
    #[allow(clippy::too_many_arguments)]
    pub async fn start_child_workflow(
        &self,
        namespace: &str,
        tenant: &str,
        parent_id: &str,
        checkpoint: &str,
        workflow: &str,
        queue: Option<&str>,
        input: serde_json::Value,
        parent_close_policy: ParentClosePolicy,
    ) -> Result<String, GatewayError> {
        let guard = self.lock_workflow(parent_id).await?;

        let result: Result<(String, bool), GatewayError> = async {
            let mut parent = self
                .load_workflow(namespace, tenant, parent_id)
                .await?
                .ok_or_else(|| {
                    GatewayError::TaskQueue(format!("workflow execution not found: {parent_id}"))
                })?;
            if !parent.status.is_active() {
                return Err(GatewayError::TaskQueue(format!(
                    "workflow execution is not active (status: {:?})",
                    parent.status
                )));
            }
            if parent.execution_context.is_some() || self.workflow_context_store.is_some() {
                return Err(GatewayError::TaskQueue("verified child workflow authority derivation is not implemented; refusing provenance loss".into()));
            }
            // Idempotent replay: the child was already started.
            if let Some(existing) = parent.checkpoint(checkpoint) {
                let child_id = existing.data["child_id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                return Ok((child_id, false));
            }

            let mut child = WorkflowExecution::new_at(
                namespace,
                tenant,
                workflow,
                queue.unwrap_or(parent.queue.as_str()),
                input.clone(),
                self.clock.now(),
            );
            child.parent_id = Some(parent_id.to_owned());
            let child_id = child.execution_id.clone();

            parent.record_checkpoint_at(
                checkpoint,
                serde_json::json!({ "child_id": child_id }),
                self.clock.now(),
            );
            parent.children.push(WorkflowChildRef {
                execution_id: child_id.clone(),
                parent_close_policy,
            });
            self.persist_workflow(&mut parent).await?;
            self.append_execution_history(
                namespace,
                tenant,
                parent_id,
                ExecutionEventType::ChildStarted {
                    child_id: child_id.clone(),
                    name: workflow.to_owned(),
                },
                None,
            )
            .await;

            // Persist + enqueue the child while still under the parent lock:
            // the child is brand new, so no other actor can contend on it.
            // Persist before enqueue, mirroring start_workflow: the parent
            // lock does not cover the child's settle path.
            let task = self.build_continuation_task(&child);
            child.current_task_id = Some(task.task_id.clone());
            self.persist_workflow(&mut child).await?;
            self.initialize_execution_history(&child.namespace, &child.tenant, &child_id)
                .await?;
            self.append_execution_history(
                namespace,
                tenant,
                &child_id,
                ExecutionEventType::ExecutionStarted {
                    name: workflow.to_owned(),
                    version: 1,
                    input,
                },
                None,
            )
            .await;
            self.enqueue_worker_task(task).await?;
            Ok((child_id, true))
        }
        .await;

        guard
            .release()
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;

        let (child_id, started) = result?;
        if started {
            debug!(parent_id = %parent_id, child_id = %child_id, "child workflow started");
        }
        Ok(child_id)
    }

    /// Load a workflow execution.
    pub async fn get_workflow_execution(
        &self,
        namespace: &str,
        tenant: &str,
        execution_id: &str,
    ) -> Result<Option<WorkflowExecution>, GatewayError> {
        self.load_workflow(namespace, tenant, execution_id).await
    }

    /// List workflow executions, most recently created first.
    pub async fn list_workflow_executions(
        &self,
        namespace: &str,
        tenant: &str,
        filter: &WorkflowFilter,
    ) -> Result<Vec<WorkflowExecution>, GatewayError> {
        Ok(self
            .list_workflow_executions_page(namespace, tenant, filter)
            .await?
            .executions)
    }

    pub async fn list_workflow_executions_page(
        &self,
        namespace: &str,
        tenant: &str,
        filter: &WorkflowFilter,
    ) -> Result<WorkflowPage, GatewayError> {
        let limit = filter
            .limit
            .unwrap_or(MAX_WORKFLOW_QUERY_LIMIT)
            .clamp(1, MAX_WORKFLOW_QUERY_LIMIT);
        let mut executions = Vec::new();
        let mut cursor = filter.cursor.clone();
        let mut examined = 0usize;
        loop {
            if executions.len() >= limit || examined >= MAX_WORKFLOW_QUERY_EXAMINED {
                break;
            }
            let storage_limit = (limit - executions.len())
                .min(100)
                .min(MAX_WORKFLOW_QUERY_EXAMINED - examined);
            let page = self
                .state
                .scan_keys_page_bounded(
                    namespace,
                    tenant,
                    KeyKind::Custom(WORKFLOW_LISTING_KIND.into()),
                    None,
                    cursor.as_deref(),
                    storage_limit,
                )
                .await?;
            examined = examined.saturating_add(page.examined);
            cursor = page.next_cursor;
            for (_, execution_id) in page.entries {
                let Some(exec) = self.load_workflow(namespace, tenant, &execution_id).await? else {
                    continue;
                };
                if filter
                    .workflow
                    .as_deref()
                    .is_some_and(|workflow| exec.workflow != workflow)
                    || filter.status.is_some_and(|status| exec.status != status)
                {
                    continue;
                }
                executions.push(exec);
            }
            if cursor.is_none() {
                break;
            }
        }
        Ok(WorkflowPage {
            executions,
            next_cursor: cursor,
            examined,
        })
    }

    /// Record a checkpoint on a running execution (called by the worker SDK
    /// after each completed step). Idempotent by checkpoint name.
    pub async fn record_workflow_checkpoint(
        &self,
        namespace: &str,
        tenant: &str,
        execution_id: &str,
        name: &str,
        data: serde_json::Value,
    ) -> Result<WorkflowCheckpoint, GatewayError> {
        if name.is_empty() {
            return Err(GatewayError::TaskQueue(
                "checkpoint name must not be empty".into(),
            ));
        }
        let guard = self.lock_workflow(execution_id).await?;
        let result: Result<WorkflowCheckpoint, GatewayError> = async {
            let mut exec = self
                .load_workflow(namespace, tenant, execution_id)
                .await?
                .ok_or_else(|| {
                    GatewayError::TaskQueue(format!("workflow execution not found: {execution_id}"))
                })?;
            if !exec.status.is_active() {
                return Err(GatewayError::TaskQueue(format!(
                    "workflow execution is not active (status: {:?})",
                    exec.status
                )));
            }
            let already = exec.checkpoint(name).is_some();
            let checkpoint = exec.record_checkpoint_at(name, data, self.clock.now());
            if !already {
                self.persist_workflow(&mut exec).await?;
                self.append_execution_history(
                    namespace,
                    tenant,
                    execution_id,
                    ExecutionEventType::CheckpointRecorded {
                        name: checkpoint.name.clone(),
                        seq: checkpoint.seq,
                    },
                    None,
                )
                .await;
            }
            Ok(checkpoint)
        }
        .await;
        guard
            .release()
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
        result
    }

    /// Deliver an external signal to a workflow execution. If the execution
    /// is awaiting this signal it resumes immediately; otherwise the signal
    /// is buffered and consumed by the next matching await.
    pub async fn signal_workflow(
        &self,
        namespace: &str,
        tenant: &str,
        execution_id: &str,
        signal_name: &str,
        payload: serde_json::Value,
    ) -> Result<(), GatewayError> {
        self.signal_workflow_delivery(namespace, tenant, execution_id, signal_name, payload, None)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn signal_workflow_delivery(
        &self,
        namespace: &str,
        tenant: &str,
        execution_id: &str,
        signal_name: &str,
        payload: serde_json::Value,
        delivery_id: Option<&str>,
    ) -> Result<(), GatewayError> {
        if signal_name.is_empty() {
            return Err(GatewayError::TaskQueue(
                "signal name must not be empty".into(),
            ));
        }
        let guard = self.lock_workflow(execution_id).await?;
        let result: Result<(), GatewayError> = async {
            let mut exec = self
                .load_workflow(namespace, tenant, execution_id)
                .await?
                .ok_or_else(|| {
                    GatewayError::TaskQueue(format!("workflow execution not found: {execution_id}"))
                })?;
            if !exec.status.is_active() && delivery_id.is_some() {
                return Ok(());
            }
            if !exec.status.is_active() {
                return Err(GatewayError::TaskQueue(format!(
                    "workflow execution is not active (status: {:?})",
                    exec.status
                )));
            }

            if let Some(id) = delivery_id {
                if exec.received_signal_ids.iter().any(|seen| seen == id) {
                    self.repair_workflow_discovery(&exec).await?;
                    return Ok(());
                }
                exec.received_signal_ids.push(id.to_owned());
            }

            self.append_execution_history(
                namespace,
                tenant,
                execution_id,
                ExecutionEventType::SignalReceived {
                    signal_name: signal_name.to_owned(),
                    payload: payload.clone(),
                },
                None,
            )
            .await;

            let awaiting_this = matches!(
                &exec.awaiting,
                Some(WorkflowAwait::Signal { signal_name: awaited, .. }) if awaited == signal_name
            );
            if awaiting_this {
                let Some(WorkflowAwait::Signal { checkpoint, .. }) = exec.awaiting.take() else {
                    unreachable!()
                };
                exec.record_checkpoint_at(&checkpoint, payload, self.clock.now());
                exec.status = WorkflowStatus::Running;
                let _ = self
                    .state
                    .remove_timeout_index(&timer_key(namespace, tenant, execution_id))
                    .await;
                self.enqueue_workflow_continuation(&mut exec).await?;
                debug!(
                    execution_id,
                    signal_name, "workflow signal consumed; resumed"
                );
            } else {
                exec.buffered_signals.push(acteon_core::BufferedSignal {
                    name: signal_name.to_owned(),
                    payload,
                    received_at: self.clock.now(),
                });
                exec.updated_at = self.clock.now();
                self.persist_workflow(&mut exec).await?;
                debug!(execution_id, signal_name, "workflow signal buffered");
            }
            Ok(())
        }
        .await;
        guard
            .release()
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
        result
    }

    /// Cancel a workflow execution. Cancels the in-flight continuation task
    /// (best-effort), notifies the parent, and applies parent-close policy
    /// to children.
    pub async fn cancel_workflow(
        &self,
        namespace: &str,
        tenant: &str,
        execution_id: &str,
        reason: Option<String>,
    ) -> Result<WorkflowExecution, GatewayError> {
        let guard = self.lock_workflow(execution_id).await?;
        let result: Result<(WorkflowExecution, Vec<FollowUp>), GatewayError> = async {
            let mut exec = self
                .load_workflow(namespace, tenant, execution_id)
                .await?
                .ok_or_else(|| {
                    GatewayError::TaskQueue(format!("workflow execution not found: {execution_id}"))
                })?;
            if !exec.status.is_active() {
                return Err(GatewayError::TaskQueue(format!(
                    "workflow execution is not active (status: {:?})",
                    exec.status
                )));
            }
            exec.status = WorkflowStatus::Cancelled;
            exec.close_pending = true;
            exec.error.clone_from(&reason);
            exec.awaiting = None;
            exec.updated_at = self.clock.now();
            let _ = self
                .state
                .remove_timeout_index(&timer_key(namespace, tenant, execution_id))
                .await;
            self.persist_workflow(&mut exec).await?;
            self.append_execution_history(
                namespace,
                tenant,
                execution_id,
                ExecutionEventType::ExecutionCancelled { reason },
                None,
            )
            .await;

            if let Some(task_id) = exec.current_task_id.clone() {
                let _ = self.cancel_worker_task(namespace, tenant, &task_id).await;
            }
            let follow_ups =
                Self::close_follow_ups(&exec, serde_json::json!({ "status": "cancelled" }));
            Ok((exec, follow_ups))
        }
        .await;
        guard
            .release()
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;

        let (exec, follow_ups) = result?;
        self.run_follow_ups(namespace, tenant, follow_ups).await?;
        self.finish_workflow_close(namespace, tenant, execution_id, exec.state_version)
            .await?;
        Ok(exec)
    }

    /// Apply the outcome of a settled continuation task to its workflow
    /// execution. Called by the task queue when a workflow task completes
    /// or fails terminally. Errors leave the task handoff pending for retry.
    pub(crate) async fn settle_workflow_task(&self, task: &WorkerTask) -> Result<(), GatewayError> {
        let Some(execution_id) = task.workflow_execution_id.clone() else {
            return Ok(());
        };
        let directive = match task.status {
            WorkerTaskStatus::Completed => {
                let result = task.result.clone().unwrap_or_default();
                match WorkflowDirective::from_task_result(&result) {
                    Some(directive) => directive,
                    // A `directive` key that failed to parse must not be
                    // mistaken for a workflow result — fail loudly instead
                    // of silently completing (e.g. a float `seconds`).
                    None if result.get("directive").is_some() => WorkflowDirective::Fail {
                        error: format!("malformed workflow directive: {result}"),
                    },
                    // A plain (non-directive) result means the workflow
                    // function returned it directly.
                    None => WorkflowDirective::Complete { result },
                }
            }
            WorkerTaskStatus::Failed | WorkerTaskStatus::Cancelled => WorkflowDirective::Fail {
                error: task
                    .error
                    .clone()
                    .unwrap_or_else(|| "workflow task failed".into()),
            },
            _ => return Ok(()),
        };
        self.apply_workflow_directive(
            &task.namespace,
            &task.tenant,
            &execution_id,
            &task.task_id,
            directive,
        )
        .await
    }

    async fn apply_workflow_complete(
        &self,
        exec: &mut WorkflowExecution,
        namespace: &str,
        tenant: &str,
        execution_id: &str,
        result: serde_json::Value,
        close_version: &mut Option<u64>,
    ) -> Result<Vec<FollowUp>, GatewayError> {
        exec.status = WorkflowStatus::Completed;
        exec.close_pending = true;
        exec.result = Some(result.clone());
        exec.awaiting = None;
        exec.updated_at = self.clock.now();
        self.persist_workflow(exec).await?;
        *close_version = exec.state_version;
        self.append_execution_history(
            namespace,
            tenant,
            execution_id,
            ExecutionEventType::ExecutionCompleted,
            None,
        )
        .await;
        debug!(execution_id, "workflow completed");
        Ok(Self::close_follow_ups(
            exec,
            serde_json::json!({ "status": "completed", "result": result }),
        ))
    }

    async fn apply_workflow_fail(
        &self,
        exec: &mut WorkflowExecution,
        namespace: &str,
        tenant: &str,
        execution_id: &str,
        error: String,
        close_version: &mut Option<u64>,
    ) -> Result<Vec<FollowUp>, GatewayError> {
        exec.status = WorkflowStatus::Failed;
        exec.close_pending = true;
        exec.error = Some(error.clone());
        exec.awaiting = None;
        exec.updated_at = self.clock.now();
        self.persist_workflow(exec).await?;
        *close_version = exec.state_version;
        self.append_execution_history(
            namespace,
            tenant,
            execution_id,
            ExecutionEventType::ExecutionFailed {
                error: error.clone(),
            },
            None,
        )
        .await;
        warn!(execution_id, error = %error, "workflow failed");
        Ok(Self::close_follow_ups(
            exec,
            serde_json::json!({ "status": "failed", "error": error }),
        ))
    }

    async fn apply_workflow_sleep(
        &self,
        exec: &mut WorkflowExecution,
        namespace: &str,
        tenant: &str,
        execution_id: &str,
        checkpoint: String,
        seconds: u64,
    ) -> Result<Vec<FollowUp>, GatewayError> {
        if exec.checkpoint(&checkpoint).is_some() {
            // Already slept (replayed suspend); continue at once.
            self.enqueue_workflow_continuation(exec).await?;
            return Ok(Vec::new());
        }
        #[allow(clippy::cast_possible_wrap)]
        let fire_at = self.clock.now() + chrono::Duration::seconds(seconds.max(1) as i64);
        exec.awaiting = Some(WorkflowAwait::Timer {
            checkpoint: checkpoint.clone(),
            fire_at,
        });
        exec.status = WorkflowStatus::WaitingTimer;
        exec.updated_at = self.clock.now();
        self.persist_workflow(exec).await?;
        self.state
            .index_timeout(
                &timer_key(namespace, tenant, execution_id),
                fire_at.timestamp_millis(),
            )
            .await?;
        self.append_execution_history(
            namespace,
            tenant,
            execution_id,
            ExecutionEventType::TimerStarted {
                step_name: checkpoint,
                fire_at,
            },
            None,
        )
        .await;
        debug!(execution_id, %fire_at, "workflow sleeping");
        Ok(Vec::new())
    }

    #[allow(clippy::too_many_arguments)]
    async fn apply_workflow_await_signal(
        &self,
        exec: &mut WorkflowExecution,
        namespace: &str,
        tenant: &str,
        execution_id: &str,
        checkpoint: String,
        name: String,
        timeout_seconds: Option<u64>,
    ) -> Result<Vec<FollowUp>, GatewayError> {
        if exec.checkpoint(&checkpoint).is_some() {
            self.enqueue_workflow_continuation(exec).await?;
            return Ok(Vec::new());
        }
        // A buffered signal satisfies the await immediately.
        if let Some(buffered) = exec.take_buffered_signal(&name) {
            exec.record_checkpoint_at(&checkpoint, buffered.payload, self.clock.now());
            exec.status = WorkflowStatus::Running;
            self.enqueue_workflow_continuation(exec).await?;
            self.append_execution_history(
                namespace,
                tenant,
                execution_id,
                ExecutionEventType::CheckpointRecorded {
                    name: checkpoint,
                    seq: exec.checkpoints.len() as u64,
                },
                None,
            )
            .await;
            return Ok(Vec::new());
        }
        #[allow(clippy::cast_possible_wrap)]
        let timeout_at =
            timeout_seconds.map(|s| self.clock.now() + chrono::Duration::seconds(s.max(1) as i64));
        exec.awaiting = Some(WorkflowAwait::Signal {
            checkpoint: checkpoint.clone(),
            signal_name: name.clone(),
            timeout_at,
        });
        exec.status = WorkflowStatus::WaitingSignal;
        exec.updated_at = self.clock.now();
        self.persist_workflow(exec).await?;
        if let Some(t) = timeout_at {
            self.state
                .index_timeout(
                    &timer_key(namespace, tenant, execution_id),
                    t.timestamp_millis(),
                )
                .await?;
        }
        self.append_execution_history(
            namespace,
            tenant,
            execution_id,
            ExecutionEventType::SignalAwaited {
                step_name: checkpoint,
                signal_name: name,
                timeout_at,
            },
            None,
        )
        .await;
        debug!(execution_id, "workflow awaiting signal");
        Ok(Vec::new())
    }

    /// Apply a directive from a settled continuation task.
    async fn apply_workflow_directive(
        &self,
        namespace: &str,
        tenant: &str,
        execution_id: &str,
        task_id: &str,
        directive: WorkflowDirective,
    ) -> Result<(), GatewayError> {
        let guard = self.lock_workflow(execution_id).await?;
        let mut close_version = None;
        let result: Result<Vec<FollowUp>, GatewayError> = async {
            let Some(mut exec) = self.load_workflow(namespace, tenant, execution_id).await? else {
                return Err(GatewayError::TaskQueue(
                    "workflow handoff target is missing".into(),
                ));
            };
            if !exec.status.is_active() {
                close_version = exec.state_version;
                return Ok(Self::terminal_workflow_follow_ups(&exec));
            }
            // Ignore directives from stale tasks (e.g. a lease expired,
            // the task was re-delivered, and the original worker finished
            // anyway — the queue's lease-token check already blocks most
            // of this; this guards the workflow side).
            if exec.current_task_id.as_deref() != Some(task_id) {
                debug!(
                    execution_id,
                    task_id, "stale workflow task settled; directive ignored"
                );
                self.repair_workflow_discovery(&exec).await?;
                return Ok(Vec::new());
            }
            exec.current_task_id = None;

            match directive {
                WorkflowDirective::Complete { result } => {
                    self.apply_workflow_complete(
                        &mut exec,
                        namespace,
                        tenant,
                        execution_id,
                        result,
                        &mut close_version,
                    )
                    .await
                }
                WorkflowDirective::Fail { error } => {
                    self.apply_workflow_fail(
                        &mut exec,
                        namespace,
                        tenant,
                        execution_id,
                        error,
                        &mut close_version,
                    )
                    .await
                }
                WorkflowDirective::Sleep {
                    checkpoint,
                    seconds,
                } => {
                    self.apply_workflow_sleep(
                        &mut exec,
                        namespace,
                        tenant,
                        execution_id,
                        checkpoint,
                        seconds,
                    )
                    .await
                }
                WorkflowDirective::AwaitSignal {
                    checkpoint,
                    name,
                    timeout_seconds,
                } => {
                    self.apply_workflow_await_signal(
                        &mut exec,
                        namespace,
                        tenant,
                        execution_id,
                        checkpoint,
                        name,
                        timeout_seconds,
                    )
                    .await
                }
            }
        }
        .await;

        guard
            .release()
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;

        let follow_ups = result?;
        self.run_follow_ups(namespace, tenant, follow_ups).await?;
        self.finish_workflow_close(namespace, tenant, execution_id, close_version)
            .await?;
        Ok(())
    }

    /// Fire due workflow timers (durable sleeps and signal-wait timeouts).
    /// Driven by the background processor on the chain-advance tick.
    pub async fn process_due_workflow_timers(&self) -> Result<usize, GatewayError> {
        let now = self.clock.now();
        // The shared timeout index returns only due entries (O(log N + M));
        // other consumers of the feed filter by their own key kind, as here.
        let expired = self
            .state
            .get_expired_timeouts(now.timestamp_millis())
            .await?;

        let mut fired = 0;
        for key in expired {
            if !key.contains(":workflow_timer:") {
                continue;
            }
            // Canonical key: {namespace}:{tenant}:workflow_timer:{execution_id}
            let parts: Vec<&str> = key.splitn(4, ':').collect();
            if parts.len() < 4 {
                continue;
            }
            let (namespace, tenant, execution_id) = (parts[0], parts[1], parts[3]);
            match self
                .fire_workflow_timer(namespace, tenant, execution_id)
                .await
            {
                Ok(true) => fired += 1,
                Ok(false) => {}
                Err(e) => {
                    warn!(execution_id, error = %e, "failed to fire workflow timer");
                }
            }
        }
        Ok(fired)
    }

    /// Fire one due timer. Returns `true` when the execution was resumed.
    async fn fire_workflow_timer(
        &self,
        namespace: &str,
        tenant: &str,
        execution_id: &str,
    ) -> Result<bool, GatewayError> {
        let guard = self.lock_workflow(execution_id).await?;
        let result: Result<bool, GatewayError> = async {
            let timer = timer_key(namespace, tenant, execution_id);
            let Some(mut exec) = self.load_workflow(namespace, tenant, execution_id).await? else {
                let _ = self.state.remove_timeout_index(&timer).await;
                return Ok(false);
            };

            let now = self.clock.now();
            match exec.awaiting.clone() {
                Some(WorkflowAwait::Timer {
                    checkpoint,
                    fire_at,
                }) if now >= fire_at => {
                    exec.record_checkpoint_at(
                        &checkpoint,
                        serde_json::json!({ "fired_at": now.to_rfc3339() }),
                        now,
                    );
                    exec.awaiting = None;
                    exec.status = WorkflowStatus::Running;
                    let _ = self.state.remove_timeout_index(&timer).await;
                    self.enqueue_workflow_continuation(&mut exec).await?;
                    self.append_execution_history(
                        namespace,
                        tenant,
                        execution_id,
                        ExecutionEventType::TimerFired {
                            step_name: checkpoint,
                        },
                        None,
                    )
                    .await;
                    Ok(true)
                }
                Some(WorkflowAwait::Signal {
                    checkpoint,
                    signal_name,
                    timeout_at: Some(timeout_at),
                }) if now >= timeout_at => {
                    exec.record_checkpoint_at(
                        &checkpoint,
                        serde_json::json!({ "timed_out": true }),
                        now,
                    );
                    exec.awaiting = None;
                    exec.status = WorkflowStatus::Running;
                    let _ = self.state.remove_timeout_index(&timer).await;
                    self.enqueue_workflow_continuation(&mut exec).await?;
                    self.append_execution_history(
                        namespace,
                        tenant,
                        execution_id,
                        ExecutionEventType::SignalTimedOut {
                            step_name: checkpoint,
                            signal_name,
                        },
                        None,
                    )
                    .await;
                    Ok(true)
                }
                _ => {
                    // Stale timer entry (the await already resolved).
                    let _ = self.state.remove_timeout_index(&timer).await;
                    Ok(false)
                }
            }
        }
        .await;
        guard
            .release()
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
        result
    }

    /// Compute the cross-execution effects of a terminal transition.
    fn close_follow_ups(
        exec: &WorkflowExecution,
        parent_payload: serde_json::Value,
    ) -> Vec<FollowUp> {
        let mut follow_ups = Vec::new();
        if let Some(parent_id) = exec.parent_id.clone() {
            follow_ups.push(FollowUp::NotifyParent {
                parent_id,
                child_id: exec.execution_id.clone(),
                payload: parent_payload,
            });
        }
        for child in &exec.children {
            if child.parent_close_policy == ParentClosePolicy::Cancel {
                follow_ups.push(FollowUp::CancelChild {
                    child_id: child.execution_id.clone(),
                });
            }
        }
        follow_ups
    }

    /// Apply cross-execution effects after releasing the receiver lock.
    async fn run_follow_ups(
        &self,
        namespace: &str,
        tenant: &str,
        follow_ups: Vec<FollowUp>,
    ) -> Result<(), GatewayError> {
        let mut first_error = None;
        for follow_up in follow_ups {
            let result = match follow_up {
                FollowUp::NotifyParent {
                    parent_id,
                    child_id,
                    payload,
                } => {
                    let signal = format!("{CHILD_RESULT_SIGNAL_PREFIX}{child_id}");
                    let delivery_id = format!("child-result:{child_id}");
                    self.signal_workflow_delivery(
                        namespace,
                        tenant,
                        &parent_id,
                        &signal,
                        payload,
                        Some(&delivery_id),
                    )
                    .await
                }
                FollowUp::CancelChild { child_id } => {
                    self.cancel_child_delivery(namespace, tenant, &child_id)
                        .await
                }
            };
            if let Err(error) = result {
                first_error.get_or_insert(error);
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    async fn cancel_child_delivery(
        &self,
        namespace: &str,
        tenant: &str,
        child_id: &str,
    ) -> Result<(), GatewayError> {
        let Some(child) = self.load_workflow(namespace, tenant, child_id).await? else {
            return Ok(());
        };
        if child.status.is_active() {
            Box::pin(self.cancel_workflow(
                namespace,
                tenant,
                child_id,
                Some("parent workflow closed".into()),
            ))
            .await?;
        } else {
            Box::pin(self.run_follow_ups(
                namespace,
                tenant,
                Self::terminal_workflow_follow_ups(&child),
            ))
            .await?;
            self.finish_workflow_close(namespace, tenant, child_id, child.state_version)
                .await?;
        }
        Ok(())
    }

    /// Build a slim continuation task referencing the execution. The worker
    /// resolves input + recorded checkpoints from the execution record (one
    /// GET per continuation), so the queued payload stays O(1) instead of
    /// re-serializing an ever-growing checkpoint snapshot on every resume.
    fn build_continuation_task(&self, exec: &WorkflowExecution) -> WorkerTask {
        let payload = serde_json::json!({
            "execution_id": exec.execution_id,
            "workflow": exec.workflow,
        });
        let mut task = WorkerTask::new_at(
            exec.namespace.as_str(),
            exec.tenant.as_str(),
            exec.queue.as_str(),
            WORKFLOW_TASK_ACTION_TYPE,
            payload,
            self.clock.now(),
        )
        .with_max_attempts(WORKFLOW_TASK_MAX_ATTEMPTS)
        .for_workflow(exec.execution_id.clone());
        task.execution_context.clone_from(&exec.execution_context);
        task
    }

    /// Persist the chosen continuation identity under the workflow lock, then
    /// publish it. Discovery repair can retry publication after a write failure.
    async fn enqueue_workflow_continuation(
        &self,
        exec: &mut WorkflowExecution,
    ) -> Result<(), GatewayError> {
        let task = self.build_continuation_task(exec);
        exec.current_task_id = Some(task.task_id.clone());
        self.persist_workflow(exec).await?;
        self.ensure_worker_task(task).await
    }

    async fn lock_workflow(
        &self,
        execution_id: &str,
    ) -> Result<Box<dyn acteon_state::LockGuard>, GatewayError> {
        self.lock
            .acquire(
                &format!("workflow:{execution_id}"),
                Duration::from_secs(30),
                Duration::from_secs(5),
            )
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))
    }

    async fn load_workflow(
        &self,
        namespace: &str,
        tenant: &str,
        execution_id: &str,
    ) -> Result<Option<WorkflowExecution>, GatewayError> {
        match self
            .state
            .get_versioned(&exec_key(namespace, tenant, execution_id))
            .await?
        {
            Some((raw, version)) => {
                let json = self.decrypt_state_value(&raw)?;
                let mut exec: WorkflowExecution = serde_json::from_str(&json).map_err(|e| {
                    GatewayError::TaskQueue(format!(
                        "failed to deserialize workflow execution: {e}"
                    ))
                })?;
                if exec.namespace != namespace
                    || exec.tenant != tenant
                    || exec.execution_id != execution_id
                {
                    return Err(GatewayError::TaskQueue(
                        "workflow record scope mismatch".into(),
                    ));
                }
                exec.state_version = Some(version);
                Ok(Some(exec))
            }
            None => Ok(None),
        }
    }

    async fn persist_workflow(&self, exec: &mut WorkflowExecution) -> Result<(), GatewayError> {
        let json = serde_json::to_string(exec).map_err(|e| {
            GatewayError::TaskQueue(format!("failed to serialize workflow execution: {e}"))
        })?;
        let stored = self.encrypt_state_value(&json)?;
        let key = exec_key(&exec.namespace, &exec.tenant, &exec.execution_id);
        let version = if let Some(version) = exec.state_version {
            if self
                .state
                .compare_and_swap(&key, version, &stored, None)
                .await?
                != CasResult::Ok
            {
                return Err(GatewayError::TaskQueue(
                    "workflow changed during update".into(),
                ));
            }
            version + 1
        } else {
            if !self.state.check_and_set(&key, &stored, None).await? {
                return Err(GatewayError::TaskQueue(
                    "workflow execution already exists".into(),
                ));
            }
            1
        };
        exec.state_version = Some(version);
        if let Err(error) = Box::pin(self.repair_workflow_listing_index(exec)).await {
            warn!(%error, execution_id = %exec.execution_id,
                "workflow listing projection deferred to canonical sweep");
        }
        Ok(())
    }
}
