use std::time::Duration;

use tracing::{debug, info, warn};

use acteon_audit::AuditRecord;
use acteon_core::chain::WaitState;
use acteon_core::{
    ChainState, ChainStatus, ChainStepConfig, ExecutionEventType, StepKind, StepResult,
    StreamEvent, StreamEventType,
};
use acteon_state::{KeyKind, StateKey};

use crate::audit_helpers::enrich_audit_metadata;
use crate::error::GatewayError;

use super::Gateway;
use crate::gateway::GatewayListPage;

impl Gateway {
    /// Persist chain state to the state store.
    ///
    /// When `ttl` is `Some`, the record will expire after the given duration.
    /// Use this for terminal chain states (completed, failed, cancelled, timed out)
    /// so they are automatically cleaned up.
    pub(crate) async fn persist_chain_state(
        &self,
        chain_key: &StateKey,
        chain_state: &mut ChainState,
        ttl: Option<Duration>,
    ) -> Result<(), GatewayError> {
        // Never expire an admitted execution independently of its receipt:
        // a lost receipt acknowledgement must not recreate a completed chain.
        let ttl = if chain_state.dispatch_receipt_id.is_some() {
            None
        } else {
            ttl
        };
        if let Some(ttl) = ttl.filter(|_| !chain_state.status.is_active()) {
            let proposed = crate::execution::retention::prepare_marker(self.clock.now(), ttl)?;
            if let Some(marker) = &mut chain_state.history_retention {
                if proposed.expires_at > marker.expires_at {
                    marker.expires_at = proposed.expires_at;
                    marker.high_water = None;
                    marker.applied = false;
                }
            } else {
                chain_state.history_retention = Some(proposed);
            }
        } else {
            chain_state.history_retention = None;
        }
        // A prepared terminal record is the recovery anchor. Native expiry is
        // only installed with the applied marker after its intent is durable.
        let ttl = chain_state
            .history_retention
            .as_ref()
            .filter(|marker| marker.applied)
            .map(|marker| crate::execution::retention::remaining(marker, self.clock.now()));
        let json = serde_json::to_string(chain_state).map_err(|e| {
            GatewayError::ChainError(format!("failed to serialize chain state: {e}"))
        })?;
        let encrypted = self.encrypt_state_value(&json)?;
        let version = if let Some(version) = chain_state.state_version {
            if self
                .state
                .compare_and_swap(chain_key, version, &encrypted, ttl)
                .await?
                != acteon_state::CasResult::Ok
            {
                return Err(GatewayError::ChainError(
                    "chain changed during update".into(),
                ));
            }
            version + 1
        } else {
            if !self.state.check_and_set(chain_key, &encrypted, ttl).await? {
                return Err(GatewayError::ChainError(
                    "chain execution already exists".into(),
                ));
            }
            1
        };
        chain_state.state_version = Some(version);
        if let Err(error) = self.finish_chain_history_retention(chain_state).await {
            warn!(%error, chain_id = %chain_state.chain_id,
                "terminal state committed; history expiry handoff remains pending");
        }
        if let Err(error) = Box::pin(self.repair_execution_listing_index(chain_state)).await {
            warn!(%error, chain_id = %chain_state.chain_id,
                "execution listing projection deferred to canonical sweep");
        }
        if let Err(error) = Box::pin(self.repair_chain_child_index(chain_state)).await {
            warn!(%error, chain_id = %chain_state.chain_id,
                "child-chain projection deferred to canonical sweep");
        }
        // Canonical state has committed. A failed secondary ticket write must
        // not misreport that mutation as rolled back; bounded canonical repair
        // recovers this crash/error gap. Each ticket generation is immutable.
        if let Err(error) = crate::execution::recovery::CHAIN_REPAIR_QUEUE
            .enqueue(
                self.state.as_ref(),
                chain_key.clone(),
                chain_state.state_version.unwrap_or(version),
                self.clock.now().timestamp_millis(),
            )
            .await
        {
            warn!(%error, chain_id = %chain_state.chain_id,
                "chain repair ticket deferred to canonical sweep");
        }
        Ok(())
    }

    /// Remove a chain from the pending chains index.
    pub(crate) async fn cleanup_pending_chain(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
    ) -> Result<(), GatewayError> {
        let pending_key = StateKey::new(namespace, tenant, KeyKind::PendingChains, chain_id);
        let _ = self.state.delete(&pending_key).await;
        let _ = self.state.remove_chain_ready_index(&pending_key).await;
        // A terminal state write and discovery cleanup are separate records.
        // If a reset wins after the terminal persist while this cleanup is
        // delayed, deleting blindly here would orphan the reset. Reload the
        // authoritative row after both deletions and rebuild its discovery
        // when it became active in the gap. A later reset writes its own
        // discovery after this check, so either ordering keeps it visible.
        if let Ok(Some(current)) = self.get_chain_status(namespace, tenant, chain_id).await
            && current.status.is_active()
            && let Err(error) = self.repair_chain_discovery(&current).await
        {
            warn!(%error, %chain_id, "active chain discovery repair after terminal cleanup failed");
        }
        Ok(())
    }

    /// Emit a step-level audit record for a chain step event.
    ///
    /// For parallel parent and sub-step audits, use
    /// [`emit_parallel_step_audit`] instead — it enriches the record with
    /// parallel-specific metadata (join policy, parent step name, sub-step
    /// results).
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn emit_chain_step_audit(
        &self,
        chain_state: &ChainState,
        step_config: &ChainStepConfig,
        step_idx: usize,
        outcome: &str,
        step_result: &StepResult,
        step_duration: std::time::Duration,
        step_payload: Option<&serde_json::Value>,
    ) {
        // Mirror the step transition into the execution history log so the
        // per-execution timeline is complete (parallel sub-steps are
        // excluded to bound event volume; their results live in the audit
        // trail and `parallel_sub_results`).
        let attempt = step_result.attempt.unwrap_or(0);
        let history_event = match outcome {
            "chain_step_completed" => Some(ExecutionEventType::StepCompleted {
                step_name: step_config.name.clone(),
                step_index: step_idx,
                attempt,
            }),
            "chain_step_failed" | "chain_step_quota_exceeded" | "chain_step_timed_out" => {
                Some(ExecutionEventType::StepFailed {
                    step_name: step_config.name.clone(),
                    step_index: step_idx,
                    attempt,
                    error: step_result.error.clone().unwrap_or_default(),
                })
            }
            "chain_step_skipped" => Some(ExecutionEventType::StepSkipped {
                step_name: step_config.name.clone(),
                step_index: step_idx,
                error: step_result.error.clone(),
            }),
            "chain_step_retrying" => Some(ExecutionEventType::StepRetrying {
                step_name: step_config.name.clone(),
                step_index: step_idx,
                attempt,
                error: step_result.error.clone().unwrap_or_default(),
            }),
            _ => None,
        };
        if let Some(event) = history_event {
            self.append_execution_history(
                &chain_state.namespace,
                &chain_state.tenant,
                &chain_state.chain_id,
                event,
                None,
            )
            .await;
        }

        self.emit_chain_step_audit_inner(
            chain_state,
            step_config,
            step_idx,
            outcome,
            step_result,
            step_duration,
            step_payload,
            None,
        )
        .await;
    }

    /// Emit a step-level audit record for a parallel sub-step or parent
    /// parallel step.
    ///
    /// `parent_step_name` identifies this record as a parallel sub-step audit
    /// when `Some`. When `None` and `step_config.is_parallel()`, the record
    /// is identified as a parallel parent step with join policy and sub-step
    /// result summary.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn emit_parallel_step_audit(
        &self,
        chain_state: &ChainState,
        step_config: &ChainStepConfig,
        step_idx: usize,
        outcome: &str,
        step_result: &StepResult,
        step_duration: std::time::Duration,
        step_payload: Option<&serde_json::Value>,
        parent_step_name: Option<&str>,
    ) {
        self.emit_chain_step_audit_inner(
            chain_state,
            step_config,
            step_idx,
            outcome,
            step_result,
            step_duration,
            step_payload,
            parent_step_name,
        )
        .await;
    }

    /// Inner implementation shared by [`emit_chain_step_audit`] and
    /// [`emit_parallel_step_audit`].
    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_lines)]
    async fn emit_chain_step_audit_inner(
        &self,
        chain_state: &ChainState,
        step_config: &ChainStepConfig,
        step_idx: usize,
        outcome: &str,
        step_result: &StepResult,
        step_duration: std::time::Duration,
        step_payload: Option<&serde_json::Value>,
        parent_step_name: Option<&str>,
    ) {
        if let Some(ref audit) = self.audit {
            let mut outcome_details = serde_json::json!({
                "step_name": step_config.name,
                "step_index": step_idx,
                "total_steps": chain_state.total_steps,
            });
            if let Some(ref body) = step_result.response_body {
                outcome_details["response_body"] = body.clone();
            }
            if let Some(ref err) = step_result.error {
                outcome_details["error"] = serde_json::Value::String(err.clone());
            }

            // --- Gap 1 & 4: Parallel sub-step identification ---
            if let Some(parent_name) = parent_step_name {
                outcome_details["is_parallel_sub_step"] = serde_json::Value::Bool(true);
                outcome_details["parent_step_name"] =
                    serde_json::Value::String(parent_name.to_owned());
                outcome_details["parent_step_index"] = serde_json::json!(step_idx);
            }

            // --- Gap 2, 4, 5: Parallel parent step identification ---
            // Use "parallel" as provider and step name as action_type, include
            // the join policy, and embed per-sub-step result summary.
            let (provider, action_type) = match step_config.kind() {
                StepKind::Parallel(group) => {
                    outcome_details["is_parallel_step"] = serde_json::Value::Bool(true);
                    let policy_str = match group.join {
                        acteon_core::chain::ParallelJoinPolicy::All => "all",
                        acteon_core::chain::ParallelJoinPolicy::Any => "any",
                    };
                    outcome_details["parallel_join_policy"] =
                        serde_json::Value::String(policy_str.to_owned());

                    // Embed sub-step result summary for self-contained auditing.
                    let sub_results: serde_json::Value = chain_state
                        .parallel_sub_results
                        .iter()
                        .map(|(name, sr)| {
                            let mut v = serde_json::json!({
                                "step_name": name,
                                "success": sr.success,
                                "completed_at": sr.completed_at.to_rfc3339(),
                            });
                            if let Some(ref err) = sr.error {
                                v["error"] = serde_json::Value::String(err.clone());
                            }
                            v
                        })
                        .collect();
                    outcome_details["parallel_sub_step_results"] = sub_results;
                    ("parallel".to_owned(), step_config.name.clone())
                }
                StepKind::Dispatch(dispatch) => {
                    outcome_details["is_dispatch_step"] = serde_json::Value::Bool(true);
                    outcome_details["dispatch_provider"] =
                        serde_json::Value::String(dispatch.provider.clone());
                    ("dispatch".to_owned(), dispatch.action_type.clone())
                }
                _ => (
                    step_config.provider.clone(),
                    step_config.action_type.clone(),
                ),
            };

            #[allow(clippy::cast_possible_truncation)]
            let dispatched_at = step_result.completed_at
                - chrono::Duration::milliseconds(step_duration.as_millis() as i64);

            #[allow(clippy::cast_possible_wrap)]
            let expires_at = self
                .effective_audit_ttl(&chain_state.namespace, &chain_state.tenant)
                .await
                .map(|secs| dispatched_at + chrono::Duration::seconds(secs as i64));

            let action_payload = if self.audit_store_payload {
                step_payload.cloned()
            } else {
                None
            };

            let record = AuditRecord {
                id: uuid::Uuid::now_v7().to_string(),
                action_id: chain_state.origin_action.id.to_string(),
                chain_id: Some(chain_state.chain_id.clone()),
                namespace: chain_state.namespace.clone(),
                tenant: chain_state.tenant.clone(),
                provider,
                action_type,
                verdict: "chain".to_owned(),
                matched_rule: None,
                outcome: outcome.to_owned(),
                action_payload,
                verdict_details: serde_json::json!({}),
                outcome_details,
                metadata: enrich_audit_metadata(&chain_state.origin_action),
                dispatched_at,
                completed_at: step_result.completed_at,
                duration_ms: u64::try_from(step_duration.as_millis()).unwrap_or(u64::MAX),
                expires_at,
                caller_id: chain_state
                    .caller
                    .as_ref()
                    .map(|c| c.id.clone())
                    .unwrap_or_default(),
                auth_method: chain_state
                    .caller
                    .as_ref()
                    .map(|c| c.auth_method.clone())
                    .unwrap_or_default(),
                record_hash: None,
                previous_hash: None,
                sequence_number: None,
                attachment_metadata: Vec::new(),
                signature: None,
                signer_id: None,
                kid: None,
                canonical_hash: None,
            };

            // Route through `emit_audit_record` so compliance mode
            // (`sync_audit_writes`) makes this durable instead of best-effort.
            self.emit_audit_record(audit, record).await;
        }
    }

    /// Emit a terminal summary audit record for a chain lifecycle event.
    pub(super) async fn emit_chain_terminal_audit(&self, chain_state: &ChainState, outcome: &str) {
        self.emit_chain_terminal_effects(chain_state, outcome, true)
            .await;
    }

    pub(crate) async fn reconcile_chain_terminal_audit(
        &self,
        chain_state: &ChainState,
        outcome: &str,
    ) {
        self.emit_chain_terminal_effects(chain_state, outcome, false)
            .await;
    }

    #[allow(clippy::too_many_lines)]
    async fn emit_chain_terminal_effects(
        &self,
        chain_state: &ChainState,
        outcome: &str,
        include_history: bool,
    ) {
        // Record the terminal outcome in the execution history. The history
        // key inherits the completed-chain TTL so it expires together with
        // the chain state.
        let terminal_event = Self::terminal_chain_history_event(chain_state, outcome);
        if include_history
            && let Some(event) = terminal_event
            && let Err(error) = self
                .append_chain_terminal_history(chain_state, event, self.completed_chain_ttl)
                .await
        {
            warn!(%error, chain_id = %chain_state.chain_id, "terminal chain history retained for recovery");
        }

        if let Some(ref audit) = self.audit {
            let now = self.clock.now();

            let step_results_json: Vec<serde_json::Value> = chain_state
                .step_results
                .iter()
                .map(|sr| match sr {
                    Some(r) => {
                        let mut v = serde_json::json!({
                            "step_name": r.step_name,
                            "success": r.success,
                            "completed_at": r.completed_at.to_rfc3339(),
                        });
                        if let Some(ref err) = r.error {
                            v["error"] = serde_json::Value::String(err.clone());
                        }
                        v
                    }
                    None => serde_json::Value::Null,
                })
                .collect();

            let status_str = match chain_state.status {
                ChainStatus::Running => "running",
                ChainStatus::Completed => "completed",
                ChainStatus::Failed => "failed",
                ChainStatus::Cancelled => "cancelled",
                ChainStatus::TimedOut => "timed_out",
                ChainStatus::WaitingSubChain => "waiting_sub_chain",
                ChainStatus::WaitingParallel => "waiting_parallel",
                ChainStatus::WaitingTimer => "waiting_timer",
                ChainStatus::WaitingSignal => "waiting_signal",
                ChainStatus::WaitingWorker => "waiting_worker",
                ChainStatus::WaitingProvider => "waiting_provider",
            };

            let mut outcome_details = serde_json::json!({
                "chain_name": chain_state.chain_name,
                "total_steps": chain_state.total_steps,
                "completed_steps": chain_state.step_results.iter().filter(|r| r.is_some()).count(),
                "current_step": chain_state.current_step,
                "status": status_str,
                "cancel_reason": chain_state.cancel_reason,
                "cancelled_by": chain_state.cancelled_by,
                "step_results": step_results_json,
            });
            if !chain_state.execution_path.is_empty() {
                outcome_details["execution_path"] = serde_json::json!(chain_state.execution_path);
            }

            // --- Gap 3 & 6: Include parallel sub-step results breakdown ---
            if !chain_state.parallel_sub_results.is_empty() {
                let sub_results: serde_json::Value = chain_state
                    .parallel_sub_results
                    .iter()
                    .map(|(name, sr)| {
                        let mut v = serde_json::json!({
                            "step_name": name,
                            "success": sr.success,
                            "completed_at": sr.completed_at.to_rfc3339(),
                        });
                        if let Some(ref body) = sr.response_body {
                            v["response_body"] = body.clone();
                        }
                        if let Some(ref err) = sr.error {
                            v["error"] = serde_json::Value::String(err.clone());
                        }
                        v
                    })
                    .collect();
                outcome_details["parallel_sub_results"] = sub_results;
            }

            #[allow(clippy::cast_possible_wrap)]
            let expires_at = self
                .effective_audit_ttl(&chain_state.namespace, &chain_state.tenant)
                .await
                .map(|secs| chain_state.started_at + chrono::Duration::seconds(secs as i64));

            let action_payload = if self.audit_store_payload {
                Some(chain_state.origin_action.payload.clone())
            } else {
                None
            };

            let duration_ms = (now - chain_state.started_at).num_milliseconds();
            #[allow(clippy::cast_sign_loss)]
            let duration_ms = duration_ms.max(0) as u64;

            let record = AuditRecord {
                // One terminal record per chain. Reconciliation uses this
                // stable ID as the durable receipt after an interrupted
                // best-effort audit write.
                id: format!("chain-terminal-{}", chain_state.chain_id),
                action_id: chain_state.origin_action.id.to_string(),
                chain_id: Some(chain_state.chain_id.clone()),
                namespace: chain_state.namespace.clone(),
                tenant: chain_state.tenant.clone(),
                provider: "chain".to_owned(),
                action_type: chain_state.chain_name.clone(),
                verdict: "chain".to_owned(),
                matched_rule: None,
                outcome: outcome.to_owned(),
                action_payload,
                verdict_details: serde_json::json!({}),
                outcome_details,
                metadata: enrich_audit_metadata(&chain_state.origin_action),
                dispatched_at: chain_state.started_at,
                completed_at: now,
                duration_ms,
                expires_at,
                caller_id: chain_state
                    .caller
                    .as_ref()
                    .map(|c| c.id.clone())
                    .unwrap_or_default(),
                auth_method: chain_state
                    .caller
                    .as_ref()
                    .map(|c| c.auth_method.clone())
                    .unwrap_or_default(),
                record_hash: None,
                previous_hash: None,
                sequence_number: None,
                attachment_metadata: Vec::new(),
                signature: None,
                signer_id: None,
                kid: None,
                canonical_hash: None,
            };

            match audit.get_by_id(&record.id).await {
                Ok(Some(_)) => {}
                Ok(None) => {
                    if let Err(error) = audit.record(record).await {
                        warn!(%error, chain_id = %chain_state.chain_id, "terminal chain audit retained for recovery");
                    }
                }
                Err(error) => {
                    warn!(%error, chain_id = %chain_state.chain_id, "terminal chain audit receipt check failed");
                }
            }
        }
    }

    /// Get the current state of a chain execution.
    pub async fn get_chain_status(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
    ) -> Result<Option<ChainState>, GatewayError> {
        let chain_key = StateKey::new(namespace, tenant, KeyKind::Chain, chain_id);
        match self.state.get_versioned(&chain_key).await? {
            Some((raw, version)) => {
                let json = self.decrypt_state_value(&raw)?;
                let mut state: ChainState = serde_json::from_str(&json).map_err(|e| {
                    GatewayError::ChainError(format!("failed to deserialize chain state: {e}"))
                })?;
                if state.namespace != namespace
                    || state.tenant != tenant
                    || state.chain_id != chain_id
                {
                    return Err(GatewayError::ChainError(
                        "chain record scope mismatch".into(),
                    ));
                }
                state.state_version = Some(version);
                Ok(Some(state))
            }
            None => Ok(None),
        }
    }

    /// List one bounded page of chain executions, optionally filtered by status.
    pub async fn list_chains_page(
        &self,
        namespace: &str,
        tenant: &str,
        status_filter: Option<&ChainStatus>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<GatewayListPage<ChainState>, GatewayError> {
        let bounded_limit = limit.clamp(1, 100);
        let deadline = Duration::from_secs(2);
        let page = tokio::time::timeout(
            deadline,
            self.state.scan_keys_page_bounded(
                namespace,
                tenant,
                KeyKind::PendingChains,
                None,
                after,
                bounded_limit,
            ),
        )
        .await
        .map_err(|_| GatewayError::State(acteon_state::StateError::Timeout(deadline)))??;

        let mut chains = Vec::new();
        for (_, val) in &page.entries {
            if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(val)
                && let Some(chain_id) = parsed.get("chain_id").and_then(|v| v.as_str())
                && let Ok(Some(state)) = self.get_chain_status(namespace, tenant, chain_id).await
                && (status_filter.is_none() || status_filter == Some(&state.status))
            {
                chains.push(state);
            }
        }

        Ok(GatewayListPage {
            entries: chains,
            next_cursor: page.next_cursor,
            examined: page.examined,
            index_migration: page.index_migration,
        })
    }

    /// List chain executions, optionally filtered by status.
    ///
    /// Traverses bounded candidate pages (up to 10 pages / 1,000 candidates).
    /// Callers requiring explicit continuation should use [`Self::list_chains_page`].
    pub async fn list_chains(
        &self,
        namespace: &str,
        tenant: &str,
        status_filter: Option<&ChainStatus>,
    ) -> Result<Vec<ChainState>, GatewayError> {
        let mut chains = Vec::new();
        let mut cursor: Option<String> = None;
        let mut data_pages = 0usize;
        let mut migration_hops = 0usize;
        while data_pages < 10 && migration_hops < 256 {
            let page = self
                .list_chains_page(namespace, tenant, status_filter, cursor.as_deref(), 100)
                .await?;
            if page.entries.is_empty() && page.index_migration {
                migration_hops += 1;
            } else {
                data_pages += 1;
                chains.extend(page.entries);
            }
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        Ok(chains)
    }

    /// Cancel a running chain. Sets status to `Cancelled` and removes from pending index.
    ///
    /// After updating the chain state, dispatches a cancel notification through
    /// the gateway pipeline. The notification target is taken from the chain
    /// config's `on_cancel` field, falling back to provider `"webhook"` and
    /// action type `"chain_cancelled"`.
    pub async fn cancel_chain(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        reason: Option<String>,
        cancelled_by: Option<String>,
    ) -> Result<ChainState, GatewayError> {
        Box::pin(self.cancel_chain_with_cascade(
            namespace,
            tenant,
            chain_id,
            reason,
            cancelled_by,
            true,
        ))
        .await
    }

    /// Linearize the authority fence before any worker or workflow projection.
    async fn fence_chain_cancellation(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
    ) -> Result<(), GatewayError> {
        if !self.provider_execution.requires_authority() {
            return Ok(());
        }
        let boundary = self.chain_execution.as_ref().ok_or_else(|| {
            GatewayError::ChainError("chain cancellation authority unavailable".into())
        })?;
        let job_id = uuid::Uuid::parse_str(chain_id)
            .map_err(|_| GatewayError::ChainError("invalid chain identity".into()))?;
        boundary
            .cancel_job(namespace, tenant, job_id)
            .await
            .map_err(|_| GatewayError::ChainError("chain cancellation fence refused".into()))
    }

    /// Discover all child chain IDs (direct links + reverse-relation scan) and
    /// enqueue durable repair tickets before releasing the parent lock.
    async fn collect_and_enqueue_child_cancellations(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        chain_state: &ChainState,
        cancelled_at: chrono::DateTime<chrono::Utc>,
    ) -> Vec<String> {
        let mut child_ids = chain_state.child_chain_ids.clone();
        match self.find_child_chain_ids(chain_state).await {
            Ok(discovered) => {
                for child_id in discovered {
                    if !child_ids.contains(&child_id) {
                        child_ids.push(child_id);
                    }
                }
            }
            Err(error) => {
                warn!(%error, %chain_id, "child cancellation discovery failed; retained links will retry");
            }
        }
        for child_id in &child_ids {
            if let Ok(Some(child)) = self.get_chain_status(namespace, tenant, child_id).await
                && child.status.is_active()
                && let Err(error) = crate::execution::recovery::CHAIN_REPAIR_QUEUE
                    .enqueue(
                        self.state.as_ref(),
                        StateKey::new(namespace, tenant, KeyKind::Chain, child_id),
                        child.state_version.unwrap_or_default(),
                        cancelled_at.timestamp_millis(),
                    )
                    .await
            {
                warn!(%error, parent_chain_id = %chain_id, child_chain_id = %child_id,
                    "child cancellation repair ticket deferred to canonical sweep");
            }
        }
        child_ids
    }

    fn emit_chain_cancelled_event(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        chain_state: &ChainState,
    ) {
        self.emit_stream_event(StreamEvent {
            id: uuid::Uuid::now_v7().to_string(),
            timestamp: self.clock.now(),
            event_type: StreamEventType::ChainCompleted {
                chain_id: chain_id.to_string(),
                status: "cancelled".to_string(),
                execution_path: chain_state.execution_path.clone(),
            },
            namespace: namespace.to_string(),
            tenant: tenant.to_string(),
            action_type: Some(chain_state.chain_name.clone()),
            action_id: Some(chain_state.origin_action.id.to_string()),
        });
    }

    /// Best-effort synchronous cancellation of each child chain after the parent
    /// lock has been released.
    async fn cascade_cancel_children(
        &self,
        namespace: &str,
        tenant: &str,
        parent_chain_id: &str,
        child_ids: &[String],
        cancelled_by: Option<&str>,
    ) {
        for child_id in child_ids {
            match Box::pin(self.cancel_chain(
                namespace,
                tenant,
                child_id,
                Some(format!("parent chain {parent_chain_id} cancelled")),
                cancelled_by.map(str::to_owned),
            ))
            .await
            {
                Ok(_) => {
                    debug!(
                        parent_chain_id = %parent_chain_id,
                        child_chain_id = %child_id,
                        "child chain cancelled"
                    );
                }
                Err(e) => {
                    debug!(
                        parent_chain_id = %parent_chain_id,
                        child_chain_id = %child_id,
                        error = %e,
                        "could not cancel child chain (may already be terminal)"
                    );
                }
            }
        }
    }

    /// Cancel one canonical row with the same authority fence and durable
    /// notification handoff as the public operation. Background repair disables
    /// the synchronous descendant walk: each child's canonical reverse relation
    /// is independently revisited by the bounded audit, including after restart
    /// or loss of the parent's cached child list.
    pub(crate) async fn cancel_chain_with_cascade(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        reason: Option<String>,
        cancelled_by: Option<String>,
        cascade: bool,
    ) -> Result<ChainState, GatewayError> {
        let chain_key = StateKey::new(namespace, tenant, KeyKind::Chain, chain_id);

        let lock_name = format!("chain:{chain_id}");
        let guard = self
            .lock
            .acquire(&lock_name, Duration::from_secs(30), Duration::from_secs(5))
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;

        let mut chain_state = self
            .get_chain_status(namespace, tenant, chain_id)
            .await?
            .ok_or_else(|| GatewayError::ChainError(format!("chain not found: {chain_id}")))?;

        if !chain_state.status.is_active() {
            guard
                .release()
                .await
                .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
            return Err(GatewayError::ChainError(format!(
                "chain is not running (status: {:?})",
                chain_state.status
            )));
        }

        self.fence_chain_cancellation(namespace, tenant, chain_id)
            .await?;

        let cancelled_at = self.clock.now();
        let chain_config = self.execution_config(&chain_state).await.ok().flatten();
        let (notify_provider, notify_action_type) = chain_config
            .as_ref()
            .and_then(|config| config.on_cancel.as_ref())
            .map_or(
                ("webhook".to_owned(), "chain_cancelled".to_owned()),
                |target| (target.provider.clone(), target.action_type.clone()),
            );
        if let Some(WaitState::Worker { task_id, .. }) = &chain_state.wait_state {
            let task_id = task_id.clone();
            let _ = self.cancel_worker_task(namespace, tenant, &task_id).await;
        }
        chain_state.status = ChainStatus::Cancelled;
        if !matches!(chain_state.wait_state, Some(WaitState::Provider { .. })) {
            chain_state.wait_state = None;
        }
        chain_state.updated_at = cancelled_at;
        chain_state.cancel_reason.clone_from(&reason);
        chain_state.cancelled_by.clone_from(&cancelled_by);
        chain_state.cancellation_handoff = Some(acteon_core::chain::ChainCancellationHandoff {
            delivery_id: uuid::Uuid::new_v4().to_string(),
            provider: notify_provider,
            action_type: notify_action_type,
            lease_token: None,
            lease_expires_at: None,
            completed_at: None,
        });
        self.persist_chain_state(&chain_key, &mut chain_state, self.completed_chain_ttl)
            .await?;
        self.cleanup_pending_chain(namespace, tenant, chain_id)
            .await?;
        self.metrics.increment_chains_cancelled();
        self.emit_chain_terminal_audit(&chain_state, "chain_cancelled")
            .await;
        self.emit_chain_cancelled_event(namespace, tenant, chain_id, &chain_state);

        let child_ids = if cascade {
            self.collect_and_enqueue_child_cancellations(
                namespace,
                tenant,
                chain_id,
                &chain_state,
                cancelled_at,
            )
            .await
        } else {
            Vec::new()
        };

        guard
            .release()
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;

        self.cascade_cancel_children(
            namespace,
            tenant,
            chain_id,
            &child_ids,
            cancelled_by.as_deref(),
        )
        .await;

        info!(chain_id = %chain_id, "chain cancelled");
        Box::pin(self.try_chain_cancellation_handoff(namespace, tenant, chain_id)).await;
        self.project_chain_to_task(&chain_state).await;

        Ok(chain_state)
    }
}
