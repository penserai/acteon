use std::time::Duration;

use sha2::{Digest, Sha256};
use tracing::{debug, warn};

use acteon_core::{
    BusApproval, BusApprovalStatus, DEFAULT_APPROVAL_TTL_MS, MAX_APPROVAL_TTL_MS, PauseKind, Task,
    TaskAuthorizationRequirement, TaskAuthorizationResolution, TaskMessage, TaskPauseResolution,
    TaskRole, TaskState,
};
use acteon_state::{CasResult, KeyKind, StateKey};

use crate::task_authorization::{
    TaskAuthorizationVerification, TaskAuthorizationVerifier, VerifiedTaskAuthorization,
};

use super::records::{DurableTaskRecord, project_task_status_push_payload, task_message_digest};
use super::{MAX_CAS_RETRY_ATTEMPTS, TaskEngine, TaskEngineError, TaskScope};

impl TaskEngine {
    /// Pause a Task for structured human input and create its
    /// [`BusApproval`] row.
    ///
    /// This is the Task-side entry point for the `BusApproval`
    /// generalization. It performs two writes:
    ///
    /// 1. Persists a fresh task-pause [`BusApproval`] row (status
    ///    `Pending`) at [`KeyKind::BusApproval`], plus a
    ///    [`KeyKind::PendingBusApprovals`] index entry so the row
    ///    appears in `status=pending` listings.
    /// 2. CAS-mutates the Task to [`TaskState::InputRequired`] and stamps the
    ///    approval id onto `Task.pending_approval_id`.
    ///
    /// `kind` must be [`PauseKind::UserInput`].
    /// [`PauseKind::OperatorApproval`] returns
    /// [`TaskEngineError::InvalidPauseKind`]; [`PauseKind::UserAuth`] returns
    /// [`TaskEngineError::AuthorizationRequirementRequired`] so callers use
    /// [`TaskEngine::pause_for_authorization`] with a host-owned binding.
    ///
    /// The transition itself can be rejected: A2A only allows
    /// `InputRequired` from `Working`, so a task
    /// still `Submitted` or already terminal cannot be paused.
    ///
    /// The two writes are not one transaction (separate state keys —
    /// the same trade-off the bus's park flow accepts). The approval
    /// row is written first. After a task-mutation error, Acteon reads
    /// the Task back: an exact matching pause proves a lost acknowledgement
    /// and is returned as success; a definitive non-match allows the orphan
    /// approval and index to be deleted. If that read is also unavailable,
    /// the approval is retained rather than risking deletion of a live gate.
    ///
    /// `ttl` defaults to [`DEFAULT_APPROVAL_TTL_MS`] and is clamped to
    /// [`MAX_APPROVAL_TTL_MS`].
    #[allow(clippy::too_many_lines)]
    pub async fn pause_for_human(
        &self,
        scope: &TaskScope,
        task_id: &str,
        kind: PauseKind,
        reason: Option<String>,
        ttl: Option<Duration>,
    ) -> Result<(Task, BusApproval), TaskEngineError> {
        if kind == PauseKind::UserAuth {
            return Err(TaskEngineError::AuthorizationRequirementRequired);
        }
        self.pause_task(scope, task_id, kind, reason, ttl, None)
            .await
    }

    /// Pause a task on an authorization request whose complete trust binding
    /// was issued by the host. Only a verifier with the pinned ID and revision
    /// can later resume it.
    pub async fn pause_for_authorization(
        &self,
        scope: &TaskScope,
        task_id: &str,
        requirement: TaskAuthorizationRequirement,
        reason: Option<String>,
        ttl: Option<Duration>,
    ) -> Result<(Task, BusApproval), TaskEngineError> {
        self.pause_task(
            scope,
            task_id,
            PauseKind::UserAuth,
            reason,
            ttl,
            Some(requirement),
        )
        .await
    }

    async fn pause_task(
        &self,
        scope: &TaskScope,
        task_id: &str,
        kind: PauseKind,
        reason: Option<String>,
        ttl: Option<Duration>,
        authorization_requirement: Option<TaskAuthorizationRequirement>,
    ) -> Result<(Task, BusApproval), TaskEngineError> {
        // A task-pause kind only — `OperatorApproval` gates a bus
        // tool-call, not a Task, and maps to no task state.
        let Some(target_state) = kind.task_state() else {
            return Err(TaskEngineError::InvalidPauseKind(kind));
        };

        let challenge_reason = reason.clone();
        let (approval, approval_key, index_key) = self
            .create_task_pause_approval(
                scope,
                task_id,
                kind,
                reason,
                ttl,
                authorization_requirement,
            )
            .await?;
        let approval_id = approval.approval_id.clone();

        // Write 2: transition the Task and stamp the approval id —
        // one CAS closure, so both land atomically on the task row.
        let key = scope.task_key(task_id);
        let stamp_id = approval_id.clone();
        let prompt_id = format!("{approval_id}.challenge");
        let mutated = self
            .cas_mutate(&key, task_id, "pause", None, move |task: &mut Task, now| {
                let prompt = challenge_reason.as_ref().map(|reason| {
                    let mut message =
                        TaskMessage::text(prompt_id.clone(), TaskRole::Agent, reason.clone());
                    message.task_id = Some(task.id.clone());
                    message.context_id.clone_from(&task.context_id);
                    message
                });
                task.transition_to_at(target_state, prompt, now)?;
                task.set_pending_approval(stamp_id.clone());
                Ok(())
            })
            .await;

        let (task, recovered) = match mutated {
            Ok(task) => (task, false),
            Err(e) => (
                self.reconcile_failed_pause(
                    scope,
                    task_id,
                    target_state,
                    &approval_id,
                    &approval_key,
                    &index_key,
                    e,
                )
                .await?,
                true,
            ),
        };
        if recovered {
            self.emit_audit(&task, "pause", Some(TaskState::Working))
                .await;
        }
        debug!(
            task_id = %task_id,
            approval_id = %approval_id,
            kind = kind.as_str(),
            recovered,
            "task paused for human",
        );
        // A successful pause always transitions `Working -> target_state`.
        self.emit_stream(
            &scope.namespace,
            &scope.tenant,
            task_id,
            acteon_core::StreamEventType::TaskTransitioned {
                task_id: task_id.to_string(),
                from: TaskState::Working,
                to: target_state,
            },
        );
        Ok((task, approval))
    }

    async fn create_task_pause_approval(
        &self,
        scope: &TaskScope,
        task_id: &str,
        kind: PauseKind,
        reason: Option<String>,
        ttl: Option<Duration>,
        authorization_requirement: Option<TaskAuthorizationRequirement>,
    ) -> Result<(BusApproval, StateKey, StateKey), TaskEngineError> {
        // Resolve + clamp the TTL, then build and validate the row.
        let ttl_ms = ttl
            .map_or(DEFAULT_APPROVAL_TTL_MS, |d| {
                u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
            })
            .min(MAX_APPROVAL_TTL_MS);
        let now = self.clock.now();
        let expires_at =
            now + chrono::Duration::milliseconds(i64::try_from(ttl_ms).unwrap_or(i64::MAX));
        let approval_id = uuid::Uuid::now_v7().to_string();
        let mut approval = BusApproval::new_task_pause(
            &approval_id,
            &scope.namespace,
            &scope.tenant,
            kind,
            task_id,
            reason,
            now,
            expires_at,
        );
        approval.authorization_requirement = authorization_requirement;
        approval.validate()?;

        // Write 1: persist the approval row. `check_and_set` so a
        // (vanishingly unlikely) UUIDv7 collision fails loudly rather
        // than clobbering an existing row.
        let approval_key = StateKey::new(
            scope.namespace.clone(),
            scope.tenant.clone(),
            KeyKind::BusApproval,
            &approval_id,
        );
        let raw = serde_json::to_string(&approval)?;
        if !self.state.check_and_set(&approval_key, &raw, None).await? {
            return Err(TaskEngineError::ApprovalConflict(approval_id));
        }
        // Pending-approvals index: lets `status=pending` listings scan
        // a smaller keyspace. Best-effort — a failed index write only
        // costs this row its place in pending-filtered listings, which
        // an unfiltered list still recovers.
        let index_key = StateKey::new(
            scope.namespace.clone(),
            scope.tenant.clone(),
            KeyKind::PendingBusApprovals,
            &approval_id,
        );
        if let Err(e) = self.state.set(&index_key, "", None).await {
            warn!(
                approval_id = %approval_id,
                error = %e,
                "failed to write pending-approvals index entry for task pause",
            );
        }
        Ok((approval, approval_key, index_key))
    }

    #[allow(clippy::too_many_arguments)]
    async fn reconcile_failed_pause(
        &self,
        scope: &TaskScope,
        task_id: &str,
        target_state: TaskState,
        approval_id: &str,
        approval_key: &StateKey,
        index_key: &StateKey,
        e: TaskEngineError,
    ) -> Result<Task, TaskEngineError> {
        match self.get_task(scope, task_id).await {
            Ok(Some(task))
                if task.status.state == target_state
                    && task.pending_approval_id.as_deref() == Some(approval_id) =>
            {
                Ok(task)
            }
            Err(read_error) => {
                warn!(%task_id, %approval_id, %e, %read_error, "task pause outcome is uncertain; retaining approval gate");
                Err(e)
            }
            Ok(_) => {
                if let Err(del) = self.state.delete(approval_key).await {
                    warn!(
                        approval_id = %approval_id,
                        error = %del,
                        "failed to delete orphan approval row after task pause failed",
                    );
                }
                let _ = self.state.delete(index_key).await;
                Err(e)
            }
        }
    }

    /// Consume the exact pending `UserInput` challenge, append its response,
    /// and resume the task in one task-row CAS.
    ///
    /// The approval row is first moved to `Approving` with a digest-only
    /// response intent.  A crash at either side of the two-row boundary is
    /// recoverable by retrying the same `(approval_id, message)`; a different
    /// response is rejected.  Raw input is stored once, in task history.
    /// `UserAuth` pauses deliberately cannot use this operation because an A2A
    /// message is not proof that an authorization challenge was satisfied.
    pub async fn resolve_input(
        &self,
        scope: &TaskScope,
        task_id: &str,
        approval_id: &str,
        message: TaskMessage,
        decided_by: impl Into<String>,
    ) -> Result<(Task, BusApproval), TaskEngineError> {
        let resolution = self
            .prepare_input_resolution(scope, task_id, approval_id, &message)
            .await?;
        let actor = decided_by.into();
        if let Err(error) = self
            .claim_input_resolution(scope, task_id, approval_id, &resolution, &actor)
            .await
        {
            if matches!(
                error,
                TaskEngineError::ChallengeExpired(_)
                    | TaskEngineError::ChallengeClosed {
                        status: BusApprovalStatus::Expired,
                        ..
                    }
            ) && let Err(expire_error) = self
                .fail_expired_input_challenge(scope, task_id, approval_id)
                .await
            {
                warn!(%task_id, %approval_id, %expire_error, "failed to project expired input challenge onto task");
            }
            return Err(error);
        }
        let task = match self
            .apply_input_resolution(scope, task_id, approval_id, &resolution, message)
            .await
        {
            Ok(task) => task,
            Err(error) => {
                // These failures are definitive reads/validation failures: no
                // task-row CAS may have committed. Close the claimed intent so
                // a concurrent cancellation or replacement challenge cannot
                // strand the approval in Approving forever. Backend, serde and
                // CAS-exhaustion errors stay Approving because their commit
                // outcome may be uncertain and an identical retry can repair.
                if matches!(
                    error,
                    TaskEngineError::NotFound(_)
                        | TaskEngineError::Validation(_)
                        | TaskEngineError::ChallengeMismatch { .. }
                        | TaskEngineError::ChallengeResponseConflict(_)
                        | TaskEngineError::ChallengeResponseContextMismatch
                ) && let Err(close_error) = self
                    .reject_abandoned_input_resolution(scope, task_id, approval_id, &resolution)
                    .await
                {
                    warn!(%task_id, %approval_id, %close_error, "failed to close abandoned task input resolution");
                }
                return Err(error);
            }
        };
        let approval = self
            .finish_input_resolution(scope, task_id, approval_id, &resolution)
            .await?;

        let index_key = StateKey::new(
            scope.namespace.clone(),
            scope.tenant.clone(),
            KeyKind::PendingBusApprovals,
            approval_id,
        );
        if let Err(error) = self.state.delete(&index_key).await {
            warn!(%approval_id, %error, "failed to remove resolved task challenge from pending index");
        }
        debug!(%task_id, %approval_id, message_id = %resolution.message_id, "task input challenge resolved");
        Ok((task, approval))
    }

    /// Verify and consume the exact host-bound `UserAuth` challenge, then
    /// resume the task without accepting or persisting credential material.
    ///
    /// The verifier is selected by the persisted requirement, never by the
    /// caller. Its successful decision is claimed before the task-row CAS.
    /// Identical retries recover either side of that two-row boundary.
    pub async fn resolve_authorization(
        &self,
        scope: &TaskScope,
        task_id: &str,
        approval_id: &str,
        verifier: &dyn TaskAuthorizationVerifier,
    ) -> Result<(Task, BusApproval), TaskEngineError> {
        let (task, approval, requirement) = self
            .prepare_authorization_resolution(scope, task_id, approval_id)
            .await?;

        // A lost response after the task CAS needs no fresh external decision:
        // the exact claimed verifier result can only be finalized, never used
        // to mutate another task or challenge.
        if task.status.state == TaskState::Working && task.pending_approval_id.is_none() {
            let resolution = approval.authorization_resolution.as_ref().ok_or_else(|| {
                TaskEngineError::AuthorizationDecisionConflict(approval_id.to_string())
            })?;
            let finished = self
                .finish_authorization_resolution(scope, task_id, approval_id, resolution)
                .await?;
            self.remove_pending_challenge(scope, approval_id).await;
            return Ok((task, finished));
        }

        if verifier.verifier_id() != requirement.verifier_id
            || verifier.revision() != requirement.verifier_revision
        {
            return Err(TaskEngineError::AuthorizationVerifierMismatch {
                expected_id: requirement.verifier_id,
                expected_revision: requirement.verifier_revision,
            });
        }

        let request = TaskAuthorizationVerification {
            scope: scope.clone(),
            task_id: task_id.to_string(),
            challenge_id: approval_id.to_string(),
            requirement: requirement.clone(),
        };
        let evidence = verifier.verify(&request).await?;
        let proposed = self.authorization_resolution(&requirement, evidence)?;
        let claimed = match self
            .claim_authorization_resolution(scope, task_id, approval_id, &proposed)
            .await
        {
            Ok(claimed) => claimed,
            Err(error) => {
                if matches!(
                    error,
                    TaskEngineError::ChallengeExpired(_)
                        | TaskEngineError::ChallengeClosed {
                            status: BusApprovalStatus::Expired,
                            ..
                        }
                ) && let Err(expire_error) = self
                    .fail_expired_authorization_challenge(scope, task_id, approval_id)
                    .await
                {
                    warn!(%task_id, %approval_id, %expire_error, "failed to project expired authorization challenge onto task");
                }
                return Err(error);
            }
        };
        let resolution = claimed.authorization_resolution.clone().ok_or_else(|| {
            TaskEngineError::AuthorizationDecisionConflict(approval_id.to_string())
        })?;

        let task = match self
            .apply_authorization_resolution(scope, task_id, approval_id, &resolution)
            .await
        {
            Ok(task) => task,
            Err(error) => {
                if matches!(
                    error,
                    TaskEngineError::NotFound(_)
                        | TaskEngineError::Validation(_)
                        | TaskEngineError::ChallengeMismatch { .. }
                ) && let Err(close_error) = self
                    .reject_abandoned_authorization_resolution(
                        scope,
                        task_id,
                        approval_id,
                        &resolution,
                    )
                    .await
                {
                    warn!(%task_id, %approval_id, %close_error, "failed to close abandoned authorization resolution");
                }
                return Err(error);
            }
        };
        let approval = self
            .finish_authorization_resolution(scope, task_id, approval_id, &resolution)
            .await?;
        self.remove_pending_challenge(scope, approval_id).await;
        debug!(%task_id, %approval_id, decision_id = %resolution.decision_id, "task authorization challenge resolved");
        Ok((task, approval))
    }

    async fn prepare_authorization_resolution(
        &self,
        scope: &TaskScope,
        task_id: &str,
        approval_id: &str,
    ) -> Result<(Task, BusApproval, TaskAuthorizationRequirement), TaskEngineError> {
        let task = self
            .get_task(scope, task_id)
            .await?
            .ok_or_else(|| TaskEngineError::NotFound(task_id.to_string()))?;
        match task.status.state {
            TaskState::AuthRequired if task.pending_approval_id.as_deref() == Some(approval_id) => {
            }
            TaskState::Working if task.pending_approval_id.is_none() => {}
            _ => {
                return Err(TaskEngineError::ChallengeMismatch {
                    task_id: task_id.to_string(),
                    approval_id: approval_id.to_string(),
                });
            }
        }
        let key = StateKey::new(
            scope.namespace.clone(),
            scope.tenant.clone(),
            KeyKind::BusApproval,
            approval_id,
        );
        let raw = self
            .state
            .get(&key)
            .await?
            .ok_or_else(|| TaskEngineError::ChallengeNotFound(approval_id.to_string()))?;
        let approval: BusApproval = serde_json::from_str(&raw)?;
        let requirement =
            Self::validate_authorization_approval(scope, task_id, approval_id, &approval)?.clone();
        Ok((task, approval, requirement))
    }

    fn authorization_resolution(
        &self,
        requirement: &TaskAuthorizationRequirement,
        evidence: VerifiedTaskAuthorization,
    ) -> Result<TaskAuthorizationResolution, TaskEngineError> {
        let now = self.clock.now();
        if evidence.verified_at > now || evidence.valid_until <= now {
            return Err(TaskEngineError::AuthorizationEvidenceExpired);
        }
        let resolution = TaskAuthorizationResolution {
            verifier_id: requirement.verifier_id.clone(),
            verifier_revision: requirement.verifier_revision,
            authorization_request_digest: hex::encode(Sha256::digest(
                requirement.authorization_request_id.as_bytes(),
            )),
            decision_id: evidence.decision_id,
            subject: evidence.subject,
            verified_at: evidence.verified_at,
            valid_until: evidence.valid_until,
        };
        // Reuse BusApproval validation as the bounded wire-shape authority.
        let mut probe = BusApproval::new_task_pause(
            "authorization-probe",
            "probe",
            "probe",
            PauseKind::UserAuth,
            "probe",
            None,
            now,
            now + chrono::Duration::seconds(1),
        );
        probe.authorization_requirement = Some(requirement.clone());
        probe.authorization_resolution = Some(resolution.clone());
        probe.status = BusApprovalStatus::Approving;
        probe.validate()?;
        Ok(resolution)
    }

    fn same_authorization_decision(
        left: &TaskAuthorizationResolution,
        right: &TaskAuthorizationResolution,
    ) -> bool {
        left.verifier_id == right.verifier_id
            && left.verifier_revision == right.verifier_revision
            && left.authorization_request_digest == right.authorization_request_digest
            && left.decision_id == right.decision_id
            && left.subject == right.subject
    }

    #[allow(clippy::too_many_lines)]
    async fn claim_authorization_resolution(
        &self,
        scope: &TaskScope,
        task_id: &str,
        approval_id: &str,
        resolution: &TaskAuthorizationResolution,
    ) -> Result<BusApproval, TaskEngineError> {
        let key = StateKey::new(
            scope.namespace.clone(),
            scope.tenant.clone(),
            KeyKind::BusApproval,
            approval_id,
        );
        for _ in 0..MAX_CAS_RETRY_ATTEMPTS {
            let Some((raw, version)) = self.state.get_versioned(&key).await? else {
                return Err(TaskEngineError::ChallengeNotFound(approval_id.to_string()));
            };
            let mut approval: BusApproval = serde_json::from_str(&raw)?;
            Self::validate_authorization_approval(scope, task_id, approval_id, &approval)?;
            match approval.status {
                BusApprovalStatus::Pending => {
                    let now = self.clock.now();
                    if now >= approval.expires_at {
                        approval.status = BusApprovalStatus::Expired;
                        approval.decided_at = Some(now);
                        approval.validate()?;
                        let payload = serde_json::to_string(&approval)?;
                        if matches!(
                            self.state
                                .compare_and_swap(&key, version, &payload, None)
                                .await?,
                            CasResult::Ok
                        ) {
                            self.remove_pending_challenge(scope, approval_id).await;
                            return Err(TaskEngineError::ChallengeExpired(approval_id.to_string()));
                        }
                        continue;
                    }
                    approval.status = BusApprovalStatus::Approving;
                    approval.authorization_resolution = Some(resolution.clone());
                    approval.decided_by = Some(resolution.subject.id().to_string());
                    approval.decided_at = Some(now);
                    approval.validate()?;
                    let payload = serde_json::to_string(&approval)?;
                    if matches!(
                        self.state
                            .compare_and_swap(&key, version, &payload, None)
                            .await?,
                        CasResult::Ok
                    ) {
                        return Ok(approval);
                    }
                }
                BusApprovalStatus::Approving | BusApprovalStatus::Approved => {
                    let Some(claimed) = approval.authorization_resolution.as_ref() else {
                        return Err(TaskEngineError::AuthorizationDecisionConflict(
                            approval_id.to_string(),
                        ));
                    };
                    if !Self::same_authorization_decision(claimed, resolution) {
                        return Err(TaskEngineError::AuthorizationDecisionConflict(
                            approval_id.to_string(),
                        ));
                    }
                    if approval.status == BusApprovalStatus::Approving {
                        let now = self.clock.now();
                        // The stable decision identity stays fixed, while a
                        // fresh verifier call may update its validity window.
                        if claimed != resolution {
                            approval.authorization_resolution = Some(resolution.clone());
                            approval.decided_at = Some(now);
                            approval.validate()?;
                            let payload = serde_json::to_string(&approval)?;
                            if matches!(
                                self.state
                                    .compare_and_swap(&key, version, &payload, None)
                                    .await?,
                                CasResult::Ok
                            ) {
                                return Ok(approval);
                            }
                            continue;
                        }
                    }
                    return Ok(approval);
                }
                BusApprovalStatus::Rejected | BusApprovalStatus::Expired => {
                    return Err(TaskEngineError::ChallengeClosed {
                        approval_id: approval_id.to_string(),
                        status: approval.status,
                    });
                }
            }
        }
        Err(TaskEngineError::ChallengeCasExhausted(
            approval_id.to_string(),
        ))
    }

    fn validate_authorization_approval<'a>(
        scope: &TaskScope,
        task_id: &str,
        approval_id: &str,
        approval: &'a BusApproval,
    ) -> Result<&'a TaskAuthorizationRequirement, TaskEngineError> {
        approval.validate()?;
        if approval.approval_id != approval_id
            || approval.namespace != scope.namespace
            || approval.tenant != scope.tenant
            || approval.task_id.as_deref() != Some(task_id)
        {
            return Err(TaskEngineError::ChallengeMismatch {
                task_id: task_id.to_string(),
                approval_id: approval_id.to_string(),
            });
        }
        if approval.kind != PauseKind::UserAuth {
            return Err(TaskEngineError::ChallengeKind {
                approval_id: approval_id.to_string(),
                actual: approval.kind,
            });
        }
        approval
            .authorization_requirement
            .as_ref()
            .ok_or_else(|| TaskEngineError::AuthorizationChallengeUnbound(approval_id.to_string()))
    }

    async fn apply_authorization_resolution(
        &self,
        scope: &TaskScope,
        task_id: &str,
        approval_id: &str,
        resolution: &TaskAuthorizationResolution,
    ) -> Result<Task, TaskEngineError> {
        let key = scope.task_key(task_id);
        let status_event_id = uuid::Uuid::now_v7().to_string();
        for _ in 0..MAX_CAS_RETRY_ATTEMPTS {
            let Some((raw, version)) = self.state.get_versioned(&key).await? else {
                return Err(TaskEngineError::NotFound(task_id.to_string()));
            };
            let mut record = DurableTaskRecord::decode(&raw)?;
            let task = &mut record.task;
            if task.status.state == TaskState::Working && task.pending_approval_id.is_none() {
                return Ok(task.clone());
            }
            if task.status.state != TaskState::AuthRequired
                || task.pending_approval_id.as_deref() != Some(approval_id)
            {
                return Err(TaskEngineError::ChallengeMismatch {
                    task_id: task_id.to_string(),
                    approval_id: approval_id.to_string(),
                });
            }
            let now = self.clock.now();
            if resolution.valid_until <= now {
                return Err(TaskEngineError::AuthorizationEvidenceExpired);
            }
            task.transition_to_at(TaskState::Working, None, now)?;
            task.updated_at = now;
            let task = record.task.clone();
            record.delivery.append(
                status_event_id.clone(),
                now,
                project_task_status_push_payload(&task, TaskState::Working, now)?,
            )?;
            let payload = record.encode()?;
            if matches!(
                self.state
                    .compare_and_swap(&key, version, &payload, None)
                    .await?,
                CasResult::Ok
            ) {
                self.sync_push_ready_hint_best_effort(&record).await;
                self.emit_audit(
                    &task,
                    "resolve_authorization",
                    Some(TaskState::AuthRequired),
                )
                .await;
                self.emit_stream(
                    &scope.namespace,
                    &scope.tenant,
                    task_id,
                    acteon_core::StreamEventType::TaskTransitioned {
                        task_id: task_id.to_string(),
                        from: TaskState::AuthRequired,
                        to: TaskState::Working,
                    },
                );
                return Ok(task.clone());
            }
        }
        Err(TaskEngineError::CasExhausted(task_id.to_string()))
    }

    async fn finish_authorization_resolution(
        &self,
        scope: &TaskScope,
        task_id: &str,
        approval_id: &str,
        resolution: &TaskAuthorizationResolution,
    ) -> Result<BusApproval, TaskEngineError> {
        let key = StateKey::new(
            scope.namespace.clone(),
            scope.tenant.clone(),
            KeyKind::BusApproval,
            approval_id,
        );
        for _ in 0..MAX_CAS_RETRY_ATTEMPTS {
            let Some((raw, version)) = self.state.get_versioned(&key).await? else {
                return Err(TaskEngineError::ChallengeNotFound(approval_id.to_string()));
            };
            let mut approval: BusApproval = serde_json::from_str(&raw)?;
            Self::validate_authorization_approval(scope, task_id, approval_id, &approval)?;
            if !approval
                .authorization_resolution
                .as_ref()
                .is_some_and(|claimed| Self::same_authorization_decision(claimed, resolution))
            {
                return Err(TaskEngineError::AuthorizationDecisionConflict(
                    approval_id.to_string(),
                ));
            }
            match approval.status {
                BusApprovalStatus::Approved => return Ok(approval),
                BusApprovalStatus::Approving => {
                    approval.status = BusApprovalStatus::Approved;
                    approval.validate()?;
                    let payload = serde_json::to_string(&approval)?;
                    if matches!(
                        self.state
                            .compare_and_swap(&key, version, &payload, None)
                            .await?,
                        CasResult::Ok
                    ) {
                        return Ok(approval);
                    }
                }
                status => {
                    return Err(TaskEngineError::ChallengeClosed {
                        approval_id: approval_id.to_string(),
                        status,
                    });
                }
            }
        }
        Err(TaskEngineError::ChallengeCasExhausted(
            approval_id.to_string(),
        ))
    }

    async fn reject_abandoned_authorization_resolution(
        &self,
        scope: &TaskScope,
        task_id: &str,
        approval_id: &str,
        resolution: &TaskAuthorizationResolution,
    ) -> Result<(), TaskEngineError> {
        let key = StateKey::new(
            scope.namespace.clone(),
            scope.tenant.clone(),
            KeyKind::BusApproval,
            approval_id,
        );
        for _ in 0..MAX_CAS_RETRY_ATTEMPTS {
            let Some((raw, version)) = self.state.get_versioned(&key).await? else {
                return Ok(());
            };
            let mut approval: BusApproval = serde_json::from_str(&raw)?;
            Self::validate_authorization_approval(scope, task_id, approval_id, &approval)?;
            match approval.status {
                BusApprovalStatus::Approving
                    if approval
                        .authorization_resolution
                        .as_ref()
                        .is_some_and(|claimed| {
                            Self::same_authorization_decision(claimed, resolution)
                        }) =>
                {
                    approval.status = BusApprovalStatus::Rejected;
                    approval.authorization_resolution = None;
                    approval.validate()?;
                    let payload = serde_json::to_string(&approval)?;
                    if matches!(
                        self.state
                            .compare_and_swap(&key, version, &payload, None)
                            .await?,
                        CasResult::Ok
                    ) {
                        self.remove_pending_challenge(scope, approval_id).await;
                        return Ok(());
                    }
                }
                BusApprovalStatus::Approving => {
                    return Err(TaskEngineError::AuthorizationDecisionConflict(
                        approval_id.to_string(),
                    ));
                }
                _ => return Ok(()),
            }
        }
        Err(TaskEngineError::ChallengeCasExhausted(
            approval_id.to_string(),
        ))
    }

    async fn fail_expired_authorization_challenge(
        &self,
        scope: &TaskScope,
        task_id: &str,
        approval_id: &str,
    ) -> Result<(), TaskEngineError> {
        let key = scope.task_key(task_id);
        let status_event_id = uuid::Uuid::now_v7().to_string();
        for _ in 0..MAX_CAS_RETRY_ATTEMPTS {
            let Some((raw, version)) = self.state.get_versioned(&key).await? else {
                return Ok(());
            };
            let mut record = DurableTaskRecord::decode(&raw)?;
            let task = &mut record.task;
            if task.status.state != TaskState::AuthRequired
                || task.pending_approval_id.as_deref() != Some(approval_id)
            {
                return Ok(());
            }
            let mut message = TaskMessage::text(
                format!("{approval_id}.expired"),
                TaskRole::Agent,
                "The authorization challenge expired before it was verified.",
            );
            message.task_id = Some(task_id.to_string());
            message.context_id.clone_from(&task.context_id);
            let now = self.clock.now();
            task.transition_to_at(TaskState::Failed, Some(message), now)?;
            let task = record.task.clone();
            record.delivery.append(
                status_event_id.clone(),
                now,
                project_task_status_push_payload(&task, TaskState::Failed, now)?,
            )?;
            let payload = record.encode()?;
            if matches!(
                self.state
                    .compare_and_swap(&key, version, &payload, None)
                    .await?,
                CasResult::Ok
            ) {
                self.sync_push_ready_hint_best_effort(&record).await;
                self.emit_audit(
                    &task,
                    "authorization_challenge_expired",
                    Some(TaskState::AuthRequired),
                )
                .await;
                self.emit_stream(
                    &scope.namespace,
                    &scope.tenant,
                    task_id,
                    acteon_core::StreamEventType::TaskTransitioned {
                        task_id: task_id.to_string(),
                        from: TaskState::AuthRequired,
                        to: TaskState::Failed,
                    },
                );
                return Ok(());
            }
        }
        Err(TaskEngineError::CasExhausted(task_id.to_string()))
    }

    async fn remove_pending_challenge(&self, scope: &TaskScope, approval_id: &str) {
        let index_key = StateKey::new(
            scope.namespace.clone(),
            scope.tenant.clone(),
            KeyKind::PendingBusApprovals,
            approval_id,
        );
        if let Err(error) = self.state.delete(&index_key).await {
            warn!(%approval_id, %error, "failed to remove resolved task challenge from pending index");
        }
    }

    async fn prepare_input_resolution(
        &self,
        scope: &TaskScope,
        task_id: &str,
        approval_id: &str,
        message: &TaskMessage,
    ) -> Result<TaskPauseResolution, TaskEngineError> {
        if message.task_id.as_deref() != Some(task_id) {
            return Err(TaskEngineError::ChallengeResponseTaskMismatch);
        }
        if message.role != TaskRole::User {
            return Err(TaskEngineError::ChallengeResponseRole);
        }
        message.validate_in_task(task_id)?;
        let resolution = TaskPauseResolution {
            message_id: message.message_id.clone(),
            content_digest: task_message_digest(message)?,
        };

        let current = self
            .get_task(scope, task_id)
            .await?
            .ok_or_else(|| TaskEngineError::NotFound(task_id.to_string()))?;
        match current.status.state {
            TaskState::InputRequired | TaskState::AuthRequired
                if current.pending_approval_id.as_deref() == Some(approval_id) => {}
            TaskState::Working if current.pending_approval_id.is_none() => {}
            _ => {
                let _ = self
                    .reject_abandoned_input_resolution(scope, task_id, approval_id, &resolution)
                    .await;
                return Err(TaskEngineError::ChallengeMismatch {
                    task_id: task_id.to_string(),
                    approval_id: approval_id.to_string(),
                });
            }
        }
        if message.context_id != current.context_id {
            let _ = self
                .reject_abandoned_input_resolution(scope, task_id, approval_id, &resolution)
                .await;
            return Err(TaskEngineError::ChallengeResponseContextMismatch);
        }

        let seed: Vec<&str> = message
            .reference_task_ids
            .iter()
            .map(String::as_str)
            .collect();
        self.check_reference_graph(scope, task_id, &seed).await?;

        if current.status.state == TaskState::InputRequired
            && current
                .history
                .iter()
                .any(|item| item.message_id == resolution.message_id)
        {
            return Err(TaskEngineError::ChallengeResponseConflict(
                approval_id.to_string(),
            ));
        }
        if current.status.state == TaskState::Working {
            let Some(applied) = current
                .history
                .iter()
                .find(|item| item.message_id == resolution.message_id)
            else {
                return Err(TaskEngineError::ChallengeMismatch {
                    task_id: task_id.to_string(),
                    approval_id: approval_id.to_string(),
                });
            };
            if task_message_digest(applied)? != resolution.content_digest {
                return Err(TaskEngineError::ChallengeResponseConflict(
                    approval_id.to_string(),
                ));
            }
        }
        Ok(resolution)
    }

    pub(super) async fn claim_input_resolution(
        &self,
        scope: &TaskScope,
        task_id: &str,
        approval_id: &str,
        resolution: &TaskPauseResolution,
        actor: &str,
    ) -> Result<BusApproval, TaskEngineError> {
        let key = StateKey::new(
            scope.namespace.clone(),
            scope.tenant.clone(),
            KeyKind::BusApproval,
            approval_id,
        );
        for _ in 0..MAX_CAS_RETRY_ATTEMPTS {
            let Some((raw, version)) = self.state.get_versioned(&key).await? else {
                return Err(TaskEngineError::ChallengeNotFound(approval_id.to_string()));
            };
            let mut approval: BusApproval = serde_json::from_str(&raw)?;
            Self::validate_input_approval(scope, task_id, approval_id, &approval)?;
            match approval.status {
                BusApprovalStatus::Pending => {
                    let now = self.clock.now();
                    if now >= approval.expires_at {
                        approval.status = BusApprovalStatus::Expired;
                        approval.decided_at = Some(now);
                        let payload = serde_json::to_string(&approval)?;
                        if matches!(
                            self.state
                                .compare_and_swap(&key, version, &payload, None)
                                .await?,
                            CasResult::Ok
                        ) {
                            let index_key = StateKey::new(
                                scope.namespace.clone(),
                                scope.tenant.clone(),
                                KeyKind::PendingBusApprovals,
                                approval_id,
                            );
                            let _ = self.state.delete(&index_key).await;
                            return Err(TaskEngineError::ChallengeExpired(approval_id.to_string()));
                        }
                        continue;
                    }
                    approval.status = BusApprovalStatus::Approving;
                    approval.task_resolution = Some(resolution.clone());
                    approval.decided_by = Some(actor.to_string());
                    approval.decided_at = Some(now);
                    approval.validate()?;
                    let payload = serde_json::to_string(&approval)?;
                    if matches!(
                        self.state
                            .compare_and_swap(&key, version, &payload, None)
                            .await?,
                        CasResult::Ok
                    ) {
                        return Ok(approval);
                    }
                }
                BusApprovalStatus::Approving | BusApprovalStatus::Approved => {
                    if approval.task_resolution.as_ref() != Some(resolution) {
                        return Err(TaskEngineError::ChallengeResponseConflict(
                            approval_id.to_string(),
                        ));
                    }
                    return Ok(approval);
                }
                BusApprovalStatus::Rejected | BusApprovalStatus::Expired => {
                    return Err(TaskEngineError::ChallengeClosed {
                        approval_id: approval_id.to_string(),
                        status: approval.status,
                    });
                }
            }
        }
        Err(TaskEngineError::ChallengeCasExhausted(
            approval_id.to_string(),
        ))
    }

    fn validate_input_approval(
        scope: &TaskScope,
        task_id: &str,
        approval_id: &str,
        approval: &BusApproval,
    ) -> Result<(), TaskEngineError> {
        approval.validate()?;
        if approval.approval_id != approval_id
            || approval.namespace != scope.namespace
            || approval.tenant != scope.tenant
            || approval.task_id.as_deref() != Some(task_id)
        {
            return Err(TaskEngineError::ChallengeMismatch {
                task_id: task_id.to_string(),
                approval_id: approval_id.to_string(),
            });
        }
        if approval.kind != PauseKind::UserInput {
            return Err(TaskEngineError::ChallengeKind {
                approval_id: approval_id.to_string(),
                actual: approval.kind,
            });
        }
        Ok(())
    }

    pub(super) async fn apply_input_resolution(
        &self,
        scope: &TaskScope,
        task_id: &str,
        approval_id: &str,
        resolution: &TaskPauseResolution,
        message: TaskMessage,
    ) -> Result<Task, TaskEngineError> {
        let key = scope.task_key(task_id);
        let status_event_id = uuid::Uuid::now_v7().to_string();
        for _ in 0..MAX_CAS_RETRY_ATTEMPTS {
            let Some((raw, version)) = self.state.get_versioned(&key).await? else {
                return Err(TaskEngineError::NotFound(task_id.to_string()));
            };
            let mut record = DurableTaskRecord::decode(&raw)?;
            let task = &mut record.task;
            if task.context_id != message.context_id {
                return Err(TaskEngineError::ChallengeResponseContextMismatch);
            }
            if task.status.state == TaskState::Working && task.pending_approval_id.is_none() {
                let Some(applied) = task
                    .history
                    .iter()
                    .find(|item| item.message_id == resolution.message_id)
                else {
                    return Err(TaskEngineError::ChallengeMismatch {
                        task_id: task_id.to_string(),
                        approval_id: approval_id.to_string(),
                    });
                };
                if task_message_digest(applied)? != resolution.content_digest {
                    return Err(TaskEngineError::ChallengeResponseConflict(
                        approval_id.to_string(),
                    ));
                }
                return Ok(task.clone());
            }
            if task.status.state != TaskState::InputRequired
                || task.pending_approval_id.as_deref() != Some(approval_id)
            {
                return Err(TaskEngineError::ChallengeMismatch {
                    task_id: task_id.to_string(),
                    approval_id: approval_id.to_string(),
                });
            }
            if task
                .history
                .iter()
                .any(|item| item.message_id == resolution.message_id)
            {
                return Err(TaskEngineError::ChallengeResponseConflict(
                    approval_id.to_string(),
                ));
            }
            task.append_history_at(message.clone(), self.clock.now())?;
            let now = self.clock.now();
            task.transition_to_at(TaskState::Working, None, now)?;
            task.updated_at = now;
            let task = record.task.clone();
            record.delivery.append(
                status_event_id.clone(),
                now,
                project_task_status_push_payload(&task, TaskState::Working, now)?,
            )?;
            let payload = record.encode()?;
            if matches!(
                self.state
                    .compare_and_swap(&key, version, &payload, None)
                    .await?,
                CasResult::Ok
            ) {
                self.sync_push_ready_hint_best_effort(&record).await;
                self.emit_audit(&task, "resolve_input", Some(TaskState::InputRequired))
                    .await;
                self.emit_stream(
                    &scope.namespace,
                    &scope.tenant,
                    task_id,
                    acteon_core::StreamEventType::TaskHistoryAppended {
                        task_id: task_id.to_string(),
                        message_id: resolution.message_id.clone(),
                    },
                );
                self.emit_stream(
                    &scope.namespace,
                    &scope.tenant,
                    task_id,
                    acteon_core::StreamEventType::TaskTransitioned {
                        task_id: task_id.to_string(),
                        from: TaskState::InputRequired,
                        to: TaskState::Working,
                    },
                );
                return Ok(task.clone());
            }
        }
        Err(TaskEngineError::CasExhausted(task_id.to_string()))
    }

    async fn finish_input_resolution(
        &self,
        scope: &TaskScope,
        task_id: &str,
        approval_id: &str,
        resolution: &TaskPauseResolution,
    ) -> Result<BusApproval, TaskEngineError> {
        let key = StateKey::new(
            scope.namespace.clone(),
            scope.tenant.clone(),
            KeyKind::BusApproval,
            approval_id,
        );
        for _ in 0..MAX_CAS_RETRY_ATTEMPTS {
            let Some((raw, version)) = self.state.get_versioned(&key).await? else {
                return Err(TaskEngineError::ChallengeNotFound(approval_id.to_string()));
            };
            let mut approval: BusApproval = serde_json::from_str(&raw)?;
            Self::validate_input_approval(scope, task_id, approval_id, &approval)?;
            if approval.task_resolution.as_ref() != Some(resolution) {
                return Err(TaskEngineError::ChallengeResponseConflict(
                    approval_id.to_string(),
                ));
            }
            match approval.status {
                BusApprovalStatus::Approved => return Ok(approval),
                BusApprovalStatus::Approving => {
                    approval.status = BusApprovalStatus::Approved;
                    approval.validate()?;
                    let payload = serde_json::to_string(&approval)?;
                    if matches!(
                        self.state
                            .compare_and_swap(&key, version, &payload, None)
                            .await?,
                        CasResult::Ok
                    ) {
                        return Ok(approval);
                    }
                }
                status => {
                    return Err(TaskEngineError::ChallengeClosed {
                        approval_id: approval_id.to_string(),
                        status,
                    });
                }
            }
        }
        Err(TaskEngineError::ChallengeCasExhausted(
            approval_id.to_string(),
        ))
    }

    async fn reject_abandoned_input_resolution(
        &self,
        scope: &TaskScope,
        task_id: &str,
        approval_id: &str,
        resolution: &TaskPauseResolution,
    ) -> Result<(), TaskEngineError> {
        let key = StateKey::new(
            scope.namespace.clone(),
            scope.tenant.clone(),
            KeyKind::BusApproval,
            approval_id,
        );
        for _ in 0..MAX_CAS_RETRY_ATTEMPTS {
            let Some((raw, version)) = self.state.get_versioned(&key).await? else {
                return Ok(());
            };
            let mut approval: BusApproval = serde_json::from_str(&raw)?;
            Self::validate_input_approval(scope, task_id, approval_id, &approval)?;
            match approval.status {
                BusApprovalStatus::Approving
                    if approval.task_resolution.as_ref() == Some(resolution) =>
                {
                    approval.status = BusApprovalStatus::Rejected;
                    approval.task_resolution = None;
                    approval.validate()?;
                    let payload = serde_json::to_string(&approval)?;
                    if matches!(
                        self.state
                            .compare_and_swap(&key, version, &payload, None)
                            .await?,
                        CasResult::Ok
                    ) {
                        let index_key = StateKey::new(
                            scope.namespace.clone(),
                            scope.tenant.clone(),
                            KeyKind::PendingBusApprovals,
                            approval_id,
                        );
                        let _ = self.state.delete(&index_key).await;
                        return Ok(());
                    }
                }
                BusApprovalStatus::Approving => {
                    return Err(TaskEngineError::ChallengeResponseConflict(
                        approval_id.to_string(),
                    ));
                }
                _ => return Ok(()),
            }
        }
        Err(TaskEngineError::ChallengeCasExhausted(
            approval_id.to_string(),
        ))
    }

    async fn fail_expired_input_challenge(
        &self,
        scope: &TaskScope,
        task_id: &str,
        approval_id: &str,
    ) -> Result<(), TaskEngineError> {
        let key = scope.task_key(task_id);
        let status_event_id = uuid::Uuid::now_v7().to_string();
        for _ in 0..MAX_CAS_RETRY_ATTEMPTS {
            let Some((raw, version)) = self.state.get_versioned(&key).await? else {
                return Ok(());
            };
            let mut record = DurableTaskRecord::decode(&raw)?;
            let task = &mut record.task;
            if task.status.state != TaskState::InputRequired
                || task.pending_approval_id.as_deref() != Some(approval_id)
            {
                return Ok(());
            }
            let mut message = TaskMessage::text(
                format!("{approval_id}.expired"),
                TaskRole::Agent,
                "The required-input challenge expired before it was resolved.",
            );
            message.task_id = Some(task_id.to_string());
            message.context_id.clone_from(&task.context_id);
            let now = self.clock.now();
            task.transition_to_at(TaskState::Failed, Some(message), now)?;
            let task = record.task.clone();
            record.delivery.append(
                status_event_id.clone(),
                now,
                project_task_status_push_payload(&task, TaskState::Failed, now)?,
            )?;
            let payload = record.encode()?;
            if matches!(
                self.state
                    .compare_and_swap(&key, version, &payload, None)
                    .await?,
                CasResult::Ok
            ) {
                self.sync_push_ready_hint_best_effort(&record).await;
                self.emit_audit(
                    &task,
                    "input_challenge_expired",
                    Some(TaskState::InputRequired),
                )
                .await;
                self.emit_stream(
                    &scope.namespace,
                    &scope.tenant,
                    task_id,
                    acteon_core::StreamEventType::TaskTransitioned {
                        task_id: task_id.to_string(),
                        from: TaskState::InputRequired,
                        to: TaskState::Failed,
                    },
                );
                return Ok(());
            }
        }
        Err(TaskEngineError::CasExhausted(task_id.to_string()))
    }
}
