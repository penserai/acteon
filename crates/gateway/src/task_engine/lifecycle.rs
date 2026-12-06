use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use tracing::{debug, warn};

use acteon_core::{
    Artifact, Task, TaskArtifactUpdateEvent, TaskMessage, TaskPushNotificationConfig, TaskRole,
    TaskState, TaskValidationError,
};
use acteon_state::{CasResult, KeyKind, StateKey};

use super::records::{
    DurableTaskCallback, DurableTaskRecord, decode_persisted_task, project_task_status_push_payload,
};
use super::{
    MAX_CAS_RETRY_ATTEMPTS, MAX_DURABLE_TASK_CALLBACKS, TaskEngine, TaskEngineError, TaskScope,
};

impl TaskEngine {
    /// Create a new task. Fails with [`TaskEngineError::AlreadyExists`]
    /// if a task with the same id already exists in the same scope.
    ///
    /// If the task's history carries `referenceTaskIds`, the reference
    /// graph is walked first — see the `check_reference_graph` method.
    pub async fn create_task(&self, task: Task) -> Result<Task, TaskEngineError> {
        self.create_task_with_push_configs(task, Vec::new()).await
    }

    /// Create a Task and its initial push configurations in one state-store
    /// insertion. Inline A2A admission uses this boundary so a runnable event
    /// can never commit before its callback cursor exists.
    pub async fn create_task_with_push_configs(
        &self,
        task: Task,
        configs: Vec<TaskPushNotificationConfig>,
    ) -> Result<Task, TaskEngineError> {
        task.validate()?;
        let scope = TaskScope::new(&task.namespace, &task.tenant);
        if self.hidden_governed_task(&scope, &task.id).await? {
            return Err(TaskEngineError::NotFound(task.id));
        }
        let seed: Vec<&str> = task
            .history
            .iter()
            .flat_map(|m| m.reference_task_ids.iter().map(String::as_str))
            .collect();
        self.check_reference_graph(&scope, &task.id, &seed).await?;
        let key = scope.task_key(&task.id);
        let mut record = DurableTaskRecord::new(task.clone());
        let mut config_ids = Vec::with_capacity(configs.len());
        for config in configs {
            Self::validate_push_config_identity(&scope, &task.id, &config)?;
            if record.delivery.callbacks.contains_key(&config.id) {
                return Err(TaskEngineError::PushConfigAlreadyExists(config.id));
            }
            config_ids.push(config.id.clone());
            record
                .delivery
                .callbacks
                .insert(config.id.clone(), DurableTaskCallback::new(config, 0));
            if record.delivery.callbacks.len() > MAX_DURABLE_TASK_CALLBACKS {
                return Err(TaskEngineError::PushConfigCapacityExceeded);
            }
        }
        record.delivery.validate(&record.task)?;
        let payload = record.encode()?;
        let inserted = self.state.check_and_set(&key, &payload, None).await?;
        if !inserted {
            return Err(TaskEngineError::AlreadyExists(task.id));
        }
        debug!(task_id = %task.id, namespace = %task.namespace, tenant = %task.tenant, "task created");
        self.emit_audit(&task, "create", None).await;
        for config_id in config_ids {
            self.emit_push_config_audit(&task, "create", &config_id)
                .await;
        }
        Ok(task)
    }

    pub(super) fn validate_push_config_identity(
        scope: &TaskScope,
        task_id: &str,
        config: &TaskPushNotificationConfig,
    ) -> Result<(), TaskEngineError> {
        config.validate()?;
        if config.task_id != task_id
            || config.namespace != scope.namespace
            || config.tenant != scope.tenant
            || config.created_at > config.updated_at
        {
            return Err(TaskEngineError::PushConfigIdentityMismatch);
        }
        Ok(())
    }

    /// Fetch a task by scope + id.
    pub async fn get_task(
        &self,
        scope: &TaskScope,
        task_id: &str,
    ) -> Result<Option<Task>, TaskEngineError> {
        Ok(self
            .get_task_versioned(scope, task_id)
            .await?
            .map(|(task, _)| task))
    }

    /// Fetch a task together with its authoritative state-store version.
    ///
    /// The version is an opaque monotonic cursor within this task key. HTTP
    /// adapters use it for conditional observation; callers must not infer
    /// task state from the number itself.
    pub async fn get_task_versioned(
        &self,
        scope: &TaskScope,
        task_id: &str,
    ) -> Result<Option<(Task, u64)>, TaskEngineError> {
        if self.hidden_governed_task(scope, task_id).await? {
            return Ok(None);
        }
        let key = scope.task_key(task_id);
        let Some((raw, version)) = self.state.get_versioned(&key).await? else {
            return Ok(None);
        };
        let task = decode_persisted_task(&raw)?;
        Ok(Some((task, version)))
    }

    /// List one bounded page of tasks in a scope.
    pub async fn list_tasks_page(
        &self,
        scope: &TaskScope,
        after: Option<&str>,
        limit: usize,
    ) -> Result<crate::gateway::GatewayListPage<Task>, TaskEngineError> {
        let bounded_limit = limit.clamp(1, 100);
        let deadline = std::time::Duration::from_secs(2);
        let page = tokio::time::timeout(
            deadline,
            self.state.scan_keys_page_bounded(
                &scope.namespace,
                &scope.tenant,
                KeyKind::A2aTask,
                None,
                after,
                bounded_limit,
            ),
        )
        .await
        .map_err(|_| TaskEngineError::State(acteon_state::StateError::Timeout(deadline)))??;

        let mut out = Vec::with_capacity(page.entries.len());
        let key_prefix = scope.task_key("").canonical();
        for (key, raw) in page.entries {
            let Some(id) = key.strip_prefix(&key_prefix) else {
                warn!("skipping task row outside its canonical scope");
                continue;
            };
            match decode_persisted_task(&raw) {
                Ok(t) => {
                    if !self.hidden_governed_task(scope, id).await? {
                        out.push(t);
                    }
                }
                Err(e) => {
                    warn!(error = %e, "skipping malformed task row during list");
                }
            }
        }
        Ok(crate::gateway::GatewayListPage {
            entries: out,
            next_cursor: page.next_cursor,
            examined: page.examined,
            index_migration: page.index_migration,
        })
    }

    /// List tasks in a scope using bounded candidate pages (up to 10 pages /
    /// 1,000 candidates). Callers requiring explicit continuation should use
    /// [`Self::list_tasks_page`].
    pub async fn list_tasks(&self, scope: &TaskScope) -> Result<Vec<Task>, TaskEngineError> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        let mut data_pages = 0usize;
        let mut migration_hops = 0usize;
        while data_pages < 10 && migration_hops < 256 {
            let page = self.list_tasks_page(scope, cursor.as_deref(), 100).await?;
            if page.entries.is_empty() && page.index_migration {
                migration_hops += 1;
            } else {
                data_pages += 1;
                out.extend(page.entries);
            }
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        Ok(out)
    }

    /// Inventory every durable A2A Task identity across the configured state
    /// backend. Migration tooling uses the value as the authority and verifies
    /// that each scanned key is its exact canonical identity before acting.
    pub async fn list_all_task_refs(&self) -> Result<Vec<(TaskScope, String)>, TaskEngineError> {
        let mut tasks = Vec::new();
        let mut after = None;
        let mut cursors = BTreeSet::new();
        loop {
            let page = self
                .state
                .scan_keys_by_kind_page(KeyKind::A2aTask, after.as_deref(), 500)
                .await?;
            for (key, raw) in page.entries {
                let record = DurableTaskRecord::decode(&raw)?;
                let scope = TaskScope::new(&record.task.namespace, &record.task.tenant);
                if key != scope.task_key(&record.task.id).canonical() {
                    return Err(TaskEngineError::InvalidDurableRecord(
                        "A2A Task row identity does not match its canonical key".into(),
                    ));
                }
                tasks.push((scope, record.task.id));
            }
            let Some(cursor) = page.next_cursor else {
                break;
            };
            if !cursors.insert(cursor.clone()) {
                return Err(TaskEngineError::InvalidDurableRecord(
                    "A2A Task inventory cursor did not advance".into(),
                ));
            }
            after = Some(cursor);
        }
        tasks.sort_by(|left, right| {
            (&left.0.namespace, &left.0.tenant, &left.1).cmp(&(
                &right.0.namespace,
                &right.0.tenant,
                &right.1,
            ))
        });
        Ok(tasks)
    }

    /// Transition a task to a new state with an optional driving
    /// message. CAS-retries on contention.
    pub async fn transition_task(
        &self,
        scope: &TaskScope,
        task_id: &str,
        next: TaskState,
        message: Option<TaskMessage>,
    ) -> Result<Task, TaskEngineError> {
        let key = scope.task_key(task_id);
        // Capture the pre-mutation state for the SSE emission. This is
        // a small extra read on top of `cas_mutate`'s own; only fired
        // when a stream sink is attached, and only used after a
        // successful transition.
        let from_state = if self.stream_tx.is_some() {
            self.get_task(scope, task_id).await?.map(|t| t.status.state)
        } else {
            None
        };
        let task = self
            .cas_mutate(
                &key,
                task_id,
                "transition",
                None,
                move |task: &mut Task, now| {
                    task.transition_to_at(next, message.clone(), now)?;
                    Ok(())
                },
            )
            .await?;
        if let Some(from) = from_state {
            self.emit_stream(
                &scope.namespace,
                &scope.tenant,
                task_id,
                acteon_core::StreamEventType::TaskTransitioned {
                    task_id: task_id.to_string(),
                    from,
                    to: task.status.state,
                },
            );
        }
        Ok(task)
    }

    /// Transition a task to [`TaskState::Failed`] **iff** it is still
    /// stale at `now` when the fresh row is loaded under CAS.
    ///
    /// This is the stale-task reaper's mutation entry point. A task
    /// that sits in a non-terminal state past its `working_ttl_ms`
    /// without recorded progress is a zombie; failing it makes that
    /// verdict durable rather than only derived on read by
    /// [`Task::is_stale_at`].
    ///
    /// Returns the updated task if it was reaped, or `None` if —
    /// between the reaper's scan and this write — the task recorded
    /// progress or reached a terminal state and is no longer stale.
    /// The staleness re-check runs against the *fresh* CAS-loaded
    /// row, so a task a producer just heartbeated is never failed out
    /// from under it. [`Task::is_stale_at`] already excludes terminal
    /// tasks, and `Failed` is a legal transition from every
    /// non-terminal state, so the transition itself cannot be
    /// rejected.
    pub async fn fail_if_stale(
        &self,
        scope: &TaskScope,
        task_id: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<Task>, TaskEngineError> {
        let key = scope.task_key(task_id);
        let reason = TaskMessage::text(
            format!("stale-reaper-{}", now.timestamp_millis()),
            TaskRole::Agent,
            "Task failed by the stale-task reaper: no recorded progress within its working TTL.",
        );
        let status_event_id = uuid::Uuid::now_v7().to_string();
        for _ in 0..MAX_CAS_RETRY_ATTEMPTS {
            let Some((raw, version)) = self.state.get_versioned(&key).await? else {
                // Task was deleted between the reaper's scan and now.
                return Ok(None);
            };
            let mut record = DurableTaskRecord::decode(&raw)?;
            let task = &mut record.task;
            // Governed work may have an unresolved external attempt. Its
            // runtime projects qualified execution evidence; elapsed time alone
            // cannot prove failure or release its retained capacity.
            if task
                .metadata
                .contains_key(crate::agent_runtime::GOVERNED_TASK_METADATA_KEY)
                || (task.is_stale_at(now)
                    && self
                        .state
                        .get(&StateKey::new(
                            scope.namespace.as_str(),
                            scope.tenant.as_str(),
                            KeyKind::Custom(crate::agent_runtime::ACCEPTANCE_KIND.into()),
                            task_id,
                        ))
                        .await?
                        .is_some())
                || !task.is_stale_at(now)
            {
                // Recorded progress or reached a terminal state since
                // the scan — no longer a zombie, leave it untouched.
                return Ok(None);
            }
            let from_state = task.status.state;
            task.transition_to_at(TaskState::Failed, Some(reason.clone()), now)?;
            let task = record.task.clone();
            record.delivery.append(
                status_event_id.clone(),
                now,
                project_task_status_push_payload(&task, TaskState::Failed, now)?,
            )?;
            let payload = record.encode()?;
            match self
                .state
                .compare_and_swap(&key, version, &payload, None)
                .await?
            {
                CasResult::Ok => {
                    self.sync_push_ready_hint_best_effort(&record).await;
                    debug!(task_id = %task_id, "stale task reaped to Failed");
                    self.emit_audit(&task, "reap", Some(from_state)).await;
                    self.emit_stream(
                        &scope.namespace,
                        &scope.tenant,
                        task_id,
                        acteon_core::StreamEventType::TaskTransitioned {
                            task_id: task_id.to_string(),
                            from: from_state,
                            to: TaskState::Failed,
                        },
                    );
                    return Ok(Some(task.clone()));
                }
                CasResult::Conflict { .. } => {
                    // Lost the race; re-read and re-evaluate staleness.
                }
            }
        }
        Err(TaskEngineError::CasExhausted(task_id.to_string()))
    }

    /// Append a history message to a task. Idempotent on
    /// `message.message_id`: a duplicate submission returns the
    /// already-committed task unmodified.
    ///
    /// Ordering, in four steps:
    ///
    /// 1. Validate the message against the parent task id — catches
    ///    the 1-hop self-cycle cheaply.
    /// 2. Read-only dedup *probe*: if this `messageId` was already
    ///    applied, return the current task immediately. A retry of an
    ///    accepted message must not pay for the reference-graph walk.
    /// 3. Walk the multi-hop reference graph — the expensive step.
    /// 4. Atomically *claim* the dedup marker, then apply the message.
    ///
    /// The marker is written only in step 4, after a successful walk:
    /// a message rejected by the walk never reaches step 4, so it
    /// does not burn its `messageId` — a corrected re-submission with
    /// the same id still applies. The probe (step 2) and the claim
    /// (step 4) are deliberately distinct: the claim's atomic
    /// `check_and_set` is the real idempotency gate under concurrent
    /// identical submissions; the probe is only a fast path that
    /// spares an already-applied retry the cost of the walk.
    pub async fn append_history(
        &self,
        scope: &TaskScope,
        task_id: &str,
        message: TaskMessage,
    ) -> Result<Task, TaskEngineError> {
        if self.hidden_governed_task(scope, task_id).await? {
            return Err(TaskEngineError::NotFound(task_id.into()));
        }
        message.validate_in_task(task_id)?;
        // Step 2: cheap read-only probe before the expensive walk.
        if self
            .message_already_applied(scope, &message.message_id)
            .await?
        {
            return self
                .get_task(scope, task_id)
                .await?
                .ok_or_else(|| TaskEngineError::NotFound(task_id.to_string()));
        }
        // Step 3: walk the reference graph this message introduces.
        let seed: Vec<&str> = message
            .reference_task_ids
            .iter()
            .map(String::as_str)
            .collect();
        self.check_reference_graph(scope, task_id, &seed).await?;
        // Step 4: claim the dedup marker only now — after a clean
        // walk — then apply. A claim that finds the marker already
        // present lost a race with a concurrent identical submission.
        if self.dedup_message(scope, &message.message_id).await? {
            return self
                .get_task(scope, task_id)
                .await?
                .ok_or_else(|| TaskEngineError::NotFound(task_id.to_string()));
        }
        let key = scope.task_key(task_id);
        // Clone the message id for the post-commit stream emission;
        // `message` itself is consumed by the closure.
        let message_id_for_emit = message.message_id.clone();
        let task = self
            .cas_mutate(
                &key,
                task_id,
                "append_history",
                None,
                move |task: &mut Task, now| {
                    task.append_history_at(message.clone(), now)?;
                    Ok(())
                },
            )
            .await?;
        self.emit_stream(
            &scope.namespace,
            &scope.tenant,
            task_id,
            acteon_core::StreamEventType::TaskHistoryAppended {
                task_id: task_id.to_string(),
                message_id: message_id_for_emit,
            },
        );
        Ok(task)
    }

    /// Apply an artifact-update event from the streaming layer,
    /// CAS-retrying on contention.
    ///
    /// Beyond the per-event structural checks of
    /// [`TaskArtifactUpdateEvent::validate`], this runs the
    /// artifact-stream gatekeeper (`Task::apply_artifact_event`):
    /// the cross-delivery invariants — no updates after a
    /// `lastChunk`, strictly in-order `chunkIndex`, and `totalChunks`
    /// completeness on close — which need the Task's stored
    /// per-artifact stream state and so are enforced inside the CAS
    /// loop.
    pub async fn apply_artifact_update(
        &self,
        scope: &TaskScope,
        event: TaskArtifactUpdateEvent,
    ) -> Result<Task, TaskEngineError> {
        event.validate()?;
        let key = scope.task_key(&event.task_id);
        // `task_id` is cloned out before the closure: `cas_mutate`
        // borrows it for error reporting while the closure moves the
        // whole `event` in to apply it. Capture the artifact id and the
        // `last_chunk` flag here too — they feed the post-commit stream
        // emission and are otherwise lost into the moved `event`.
        let task_id = event.task_id.clone();
        let artifact_id_for_emit = event.artifact.artifact_id.clone();
        let last_chunk_for_emit = event.last_chunk;
        let task = self
            .cas_mutate(
                &key,
                &task_id,
                "artifact_update",
                Some((artifact_id_for_emit.clone(), last_chunk_for_emit)),
                move |task: &mut Task, now| {
                    task.apply_artifact_event_at(&event, now)?;
                    Ok(())
                },
            )
            .await?;
        self.emit_stream(
            &scope.namespace,
            &scope.tenant,
            &task_id,
            acteon_core::StreamEventType::TaskArtifactUpdated {
                task_id: task_id.clone(),
                artifact_id: artifact_id_for_emit,
                last_chunk: last_chunk_for_emit,
            },
        );
        Ok(task)
    }

    /// Record a liveness heartbeat. Bumps `last_progress_at` without
    /// changing state — for long-running tasks that produce no
    /// intermediate output but want to defeat the staleness reaper.
    pub async fn record_progress(
        &self,
        scope: &TaskScope,
        task_id: &str,
    ) -> Result<Task, TaskEngineError> {
        let key = scope.task_key(task_id);
        self.cas_mutate(&key, task_id, "progress", None, |task: &mut Task, now| {
            task.record_progress_at(now);
            Ok(())
        })
        .await
    }

    /// Stamp a pending approval id on a task — the single-source-of-
    /// truth pointer for "this task is paused awaiting human X." The
    /// caller is responsible for separately transitioning the task to
    /// `InputRequired` or `AuthRequired`.
    pub async fn set_pending_approval(
        &self,
        scope: &TaskScope,
        task_id: &str,
        approval_id: String,
    ) -> Result<Task, TaskEngineError> {
        let key = scope.task_key(task_id);
        self.cas_mutate(
            &key,
            task_id,
            "pending_approval",
            None,
            move |task: &mut Task, _now| {
                task.set_pending_approval(approval_id.clone());
                Ok(())
            },
        )
        .await
    }

    /// Set the linked Acteon Chain id on a Task. Pass `Some(chain_id)`
    /// to link the task to an executing chain, or `None` to unlink.
    /// The matching `ChainState.task_id` is set separately by
    /// [`crate::task_chain_bridge::link_task_to_chain`], which
    /// coordinates both sides of the link.
    pub async fn link_to_chain(
        &self,
        scope: &TaskScope,
        task_id: &str,
        chain_id: Option<String>,
    ) -> Result<Task, TaskEngineError> {
        let key = scope.task_key(task_id);
        self.cas_mutate(
            &key,
            task_id,
            "link_chain",
            None,
            move |task: &mut Task, _now| {
                task.chain_id.clone_from(&chain_id);
                Ok(())
            },
        )
        .await
    }

    /// Direct artifact upsert (e.g. from a non-streaming producer).
    /// `apply_artifact_update` is the preferred entry; this is a
    /// convenience for callers that aren't producing wire events.
    pub async fn upsert_artifact(
        &self,
        scope: &TaskScope,
        task_id: &str,
        artifact: Artifact,
        append: bool,
    ) -> Result<Task, TaskEngineError> {
        let key = scope.task_key(task_id);
        // Capture the artifact id before the closure consumes
        // `artifact`. Non-stream callers don't carry a `last_chunk`
        // signal; `false` is the safe default — a subscriber treats it
        // as "more may follow," and a follow-up `apply_artifact_update`
        // is the only path that can flip it to `true`.
        let artifact_id_for_emit = artifact.artifact_id.clone();
        let task = self
            .cas_mutate(
                &key,
                task_id,
                "artifact_upsert",
                Some((artifact_id_for_emit.clone(), false)),
                move |task: &mut Task, now| {
                    task.upsert_artifact_at(artifact.clone(), append, now)?;
                    Ok(())
                },
            )
            .await?;
        self.emit_stream(
            &scope.namespace,
            &scope.tenant,
            task_id,
            acteon_core::StreamEventType::TaskArtifactUpdated {
                task_id: task_id.to_string(),
                artifact_id: artifact_id_for_emit,
                last_chunk: false,
            },
        );
        Ok(task)
    }

    /// Check every read and CAS retry against the immutable acceptance identity.
    pub(crate) fn validate_governed_projection(
        task: &Task,
        expected: &Task,
    ) -> Result<(), TaskValidationError> {
        task.validate()?;
        if task.id != expected.id
            || task.namespace != expected.namespace
            || task.tenant != expected.tenant
            || task.context_id != expected.context_id
            || task.chain_id.is_some()
            || task
                .metadata
                .get(crate::agent_runtime::GOVERNED_TASK_METADATA_KEY)
                != expected
                    .metadata
                    .get(crate::agent_runtime::GOVERNED_TASK_METADATA_KEY)
            || task
                .history
                .first()
                .map(serde_json::to_value)
                .transpose()
                .map_err(|_| TaskValidationError::PartDataInvalid)?
                != expected
                    .history
                    .first()
                    .map(serde_json::to_value)
                    .transpose()
                    .map_err(|_| TaskValidationError::PartDataInvalid)?
            || task
                .artifacts
                .iter()
                .any(|artifact| artifact.artifact_id != "governed-result")
        {
            return Err(TaskValidationError::IdentityMismatch);
        }
        Ok(())
    }

    /// Idempotent runtime projection; only its governed executor can start effects.
    pub(crate) async fn start_governed_task(
        &self,
        scope: &TaskScope,
        expected: &Task,
    ) -> Result<Task, TaskEngineError> {
        let task_id = expected.id.as_str();
        let key = scope.task_key(task_id);
        let mut transitioned = false;
        let task = self
            .cas_mutate(&key, task_id, "governed_working", None, |task, now| {
                Self::validate_governed_projection(task, expected)?;
                if task.status.state.is_terminal() {
                    transitioned = false;
                    return Ok(());
                }
                if !matches!(task.status.state, TaskState::Submitted | TaskState::Working) {
                    return Err(TaskValidationError::IllegalTransition {
                        from: task.status.state,
                        to: TaskState::Working,
                    });
                }
                transitioned = task.status.state != TaskState::Working;
                if transitioned {
                    task.transition_to_at(TaskState::Working, None, now)?;
                }
                Ok(())
            })
            .await?;
        if transitioned {
            self.emit_stream(
                &scope.namespace,
                &scope.tenant,
                task_id,
                acteon_core::StreamEventType::TaskTransitioned {
                    task_id: task_id.into(),
                    from: TaskState::Submitted,
                    to: TaskState::Working,
                },
            );
        }
        Ok(task)
    }

    /// Atomically project known governed completion and its result artifact.
    /// This host-only helper does not authorize execution. Same-result concurrent
    /// observers may repair/replay the projection without a second transition.
    pub(crate) async fn project_governed_result(
        &self,
        scope: &TaskScope,
        expected: &Task,
        next: TaskState,
        artifact: Artifact,
    ) -> Result<Task, TaskEngineError> {
        let task_id = expected.id.as_str();
        let key = scope.task_key(task_id);
        let mut transitioned = false;
        let artifact_id = artifact.artifact_id.clone();
        let task = self
            .cas_mutate(
                &key,
                task_id,
                "governed_result",
                Some((artifact_id.clone(), true)),
                |task, now| {
                    Self::validate_governed_projection(task, expected)?;
                    transitioned = task.status.state != next;
                    if transitioned {
                        // A missing projection is rebuilt as Submitted. A durable,
                        // qualified completion receipt authorizes repairing both
                        // transitions in this CAS without starting another effect.
                        if task.status.state == TaskState::Submitted {
                            task.transition_to_at(TaskState::Working, None, now)?;
                        }
                        task.transition_to_at(next, None, now)?;
                    }
                    task.upsert_artifact_at(artifact.clone(), false, now)?;
                    Ok(())
                },
            )
            .await?;
        self.emit_stream(
            &scope.namespace,
            &scope.tenant,
            task_id,
            acteon_core::StreamEventType::TaskArtifactUpdated {
                task_id: task_id.into(),
                artifact_id,
                last_chunk: true,
            },
        );
        if transitioned {
            self.emit_stream(
                &scope.namespace,
                &scope.tenant,
                task_id,
                acteon_core::StreamEventType::TaskTransitioned {
                    task_id: task_id.into(),
                    from: TaskState::Working,
                    to: next,
                },
            );
        }
        Ok(task)
    }
}
