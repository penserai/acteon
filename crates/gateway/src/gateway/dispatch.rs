use std::sync::Arc;
use std::time::Duration;

use tracing::{debug, info, instrument, warn};

use acteon_core::{Action, ActionOutcome, Caller, StreamEvent, StreamEventType, sanitize_outcome};
use acteon_executor::ProviderExecutionAdmission;
use acteon_rules::{EvalContext, RuleEngine, RuleVerdict};

use crate::audit_helpers::{build_audit_record, build_intent_audit_record, matched_rule_name};
use crate::error::GatewayError;

use super::chains::{
    CHAIN_ANCESTRY_LABEL, CHAIN_PARENT_ID_LABEL, CHAIN_PARENT_STEP_LABEL, CHAIN_ROOT_ACTION_LABEL,
};
use super::{DispatchLockGuard, DispatchOrigin, Gateway};

impl Gateway {
    /// Dispatch a single action through the full gateway pipeline.
    ///
    /// This acquires a per-action distributed lock, evaluates rules, and
    /// executes (or skips) the action according to the resulting verdict.
    #[instrument(
        skip(self),
        fields(
            action.id = %action.id,
            action.namespace = %action.namespace,
            action.provider = %action.provider,
        )
    )]
    pub async fn dispatch(
        &self,
        action: Action,
        caller: Option<&Caller>,
    ) -> Result<ActionOutcome, GatewayError> {
        self.dispatch_inner(action, caller, false, DispatchOrigin::External)
            .await
    }

    /// Dispatch with private host admission for final selected provider work.
    /// Rule modifications and routing happen before admission. This proof is
    /// passed explicitly and is not inherited by background or child work.
    pub async fn dispatch_with_execution_admission(
        &self,
        action: Action,
        caller: Option<&Caller>,
        execution_admission: &dyn ProviderExecutionAdmission,
    ) -> Result<ActionOutcome, GatewayError> {
        if !self.provider_execution.requires_authority() {
            return Ok(ActionOutcome::Failed(acteon_core::ActionError {
                code: "EXECUTION_MEDIATOR_REQUIRED".into(),
                message: "Execution admission requires an authority-enforcing mediator".into(),
                retryable: false,
                attempts: 0,
            }));
        }
        self.dispatch_pipeline(
            action,
            caller,
            false,
            DispatchOrigin::External,
            None,
            Some(execution_admission),
        )
        .await
    }

    /// Dispatch in dry-run mode: evaluates rules and returns the verdict without
    /// executing, recording state, or emitting audit records.
    pub async fn dispatch_dry_run(
        &self,
        action: Action,
        caller: Option<&Caller>,
    ) -> Result<ActionOutcome, GatewayError> {
        self.dispatch_inner(action, caller, true, DispatchOrigin::External)
            .await
    }

    /// Dispatch an internally synthesized action whose quota was already counted.
    /// Intended for trusted recurring/group consumers, never transport input.
    pub async fn dispatch_precounted_action(
        &self,
        action: Action,
    ) -> Result<ActionOutcome, GatewayError> {
        self.dispatch_inner(action, None, false, DispatchOrigin::Precounted)
            .await
    }

    /// Inner dispatch implementation shared by normal and dry-run modes.
    #[allow(clippy::too_many_lines)]
    #[instrument(
        name = "gateway.dispatch",
        skip(self, action, caller),
        fields(
            action.id = %action.id,
            action.namespace = %action.namespace,
            action.tenant = %action.tenant,
            action.provider = %action.provider,
            action.action_type = %action.action_type,
            dry_run,
        )
    )]
    pub(crate) async fn dispatch_inner(
        &self,
        action: Action,
        caller: Option<&Caller>,
        dry_run: bool,
        origin: DispatchOrigin,
    ) -> Result<ActionOutcome, GatewayError> {
        self.dispatch_pipeline(action, caller, dry_run, origin, None, None)
            .await
    }

    pub(crate) async fn dispatch_pipeline(
        &self,
        action: Action,
        caller: Option<&Caller>,
        dry_run: bool,
        origin: DispatchOrigin,
        admission: Option<&crate::admission::DispatchAttempt>,
        execution_admission: Option<&dyn ProviderExecutionAdmission>,
    ) -> Result<ActionOutcome, GatewayError> {
        let original = self.dlq.as_ref().map(|_| action.clone());
        let pipeline = Box::pin(self.dispatch_pipeline_inner(
            action,
            caller,
            dry_run,
            origin,
            admission,
            execution_admission,
        ));
        match original {
            Some(original) => acteon_executor::dlq::with_original_action(original, pipeline).await,
            None => pipeline.await,
        }
    }

    #[allow(clippy::too_many_lines)]
    async fn dispatch_pipeline_inner(
        &self,
        mut action: Action,
        caller: Option<&Caller>,
        dry_run: bool,
        origin: DispatchOrigin,
        admission: Option<&crate::admission::DispatchAttempt>,
        execution_admission: Option<&dyn ProviderExecutionAdmission>,
    ) -> Result<ActionOutcome, GatewayError> {
        let engine = self.rule_snapshot();
        if !dry_run && self.provider_execution.requires_authority() && execution_admission.is_none()
        {
            return Ok(ActionOutcome::Failed(acteon_core::ActionError {
                code: "EXECUTION_AUTHORITY_REQUIRED".into(),
                message: "Private execution admission is required".into(),
                retryable: false,
                attempts: 0,
            }));
        }
        // Chain causality labels are gateway-owned. Strip caller-supplied
        // values at the public boundary so an action cannot forge a parent
        // relationship or bypass ancestry/depth checks. Trusted redispatches
        // (chain and scheduled actions) retain the labels stamped internally.
        if origin == DispatchOrigin::External {
            for key in [
                CHAIN_ANCESTRY_LABEL,
                CHAIN_PARENT_ID_LABEL,
                CHAIN_PARENT_STEP_LABEL,
                CHAIN_ROOT_ACTION_LABEL,
            ] {
                action.metadata.labels.remove(key);
            }
        }

        self.metrics.increment_dispatched();
        let start = self.clock.monotonic();
        let dispatched_at = self.clock.now();
        let event_id = uuid::Uuid::now_v7().to_string();

        // 1. Build a lock name scoped to this specific action.
        let lock_name = format!(
            "dispatch:{}:{}:{}",
            action.namespace, action.tenant, action.id
        );

        // In dry-run mode, skip lock acquisition, state mutation, and audit.
        let mut guard = DispatchLockGuard(if dry_run {
            None
        } else {
            // 2. Acquire the distributed lock with a 30-second TTL and 5-second timeout.
            Some(
                self.lock
                    .acquire(&lock_name, Duration::from_secs(30), Duration::from_secs(5))
                    .await
                    .map_err(|e| GatewayError::LockFailed(e.to_string()))?,
            )
        });

        if !dry_run {
            info!("distributed lock acquired");
        }

        // 2b. Quota check (skip in dry-run mode).
        //
        // Degrade outcomes swap the action's provider and
        // re-enter the quota check so that (a) the fallback
        // provider's own budget is actually enforced and
        // (b) the dispatch path continues through rule
        // evaluation and execution on the fallback instead of
        // returning a misleading success-like "degraded" outcome
        // without ever sending the message. The hop limit caps
        // how many fallbacks a single dispatch can traverse so
        // a misconfigured chain of degrade policies cannot loop.
        if !dry_run && matches!(origin, DispatchOrigin::External | DispatchOrigin::Chain) {
            const MAX_QUOTA_DEGRADE_HOPS: usize = 3;
            let mut hops = 0usize;
            let mut terminal: Option<ActionOutcome> = None;
            loop {
                let principal = caller.map(|c| c.id.as_str());
                let outcome = if hops == 0 {
                    self.check_quota(&action, principal).await?
                } else {
                    // After a degrade swap, only re-evaluate
                    // provider-scoped policies so we do not
                    // double-charge the generic (tenant-wide)
                    // budget that already produced the initial
                    // degrade verdict.
                    self.check_quota_fallback(&action, principal).await?
                };
                let Some(outcome) = outcome else {
                    break;
                };
                match outcome {
                    ActionOutcome::QuotaExceeded {
                        ref overage_behavior,
                        ..
                    } if overage_behavior.starts_with("degrade:") => {
                        if hops >= MAX_QUOTA_DEGRADE_HOPS {
                            warn!(
                                hops,
                                "quota degrade hop limit reached — returning QuotaExceeded instead of cascading further"
                            );
                            terminal = Some(outcome);
                            break;
                        }
                        if let Some(fallback) = overage_behavior.strip_prefix("degrade:") {
                            info!(
                                from = %action.provider,
                                to = %fallback,
                                "quota exceeded — degrading to fallback provider"
                            );
                            action.provider = fallback.into();
                            hops += 1;
                            continue;
                        }
                        terminal = Some(outcome);
                        break;
                    }
                    _ => {
                        terminal = Some(outcome);
                        break;
                    }
                }
            }
            if let Some(outcome) = terminal {
                let dummy_verdict = RuleVerdict::Allow(None);
                if let Some(ref audit) = self.audit {
                    let record = build_audit_record(
                        self.clock.now(),
                        event_id.clone(),
                        &action,
                        &dummy_verdict,
                        &outcome,
                        dispatched_at,
                        self.clock.monotonic().saturating_sub(start),
                        self.effective_audit_ttl(&action.namespace, &action.tenant)
                            .await,
                        self.audit_store_payload,
                        caller,
                    );
                    self.emit_audit_record(audit, record).await;
                }
                let stream_event = StreamEvent {
                    id: event_id,
                    timestamp: dispatched_at,
                    event_type: StreamEventType::ActionDispatched {
                        outcome: sanitize_outcome(&outcome),
                        provider: action.provider.to_string(),
                    },
                    namespace: action.namespace.to_string(),
                    tenant: action.tenant.to_string(),
                    action_type: Some(action.action_type.clone()),
                    action_id: Some(action.id.to_string()),
                };
                let _ = self.stream_tx.send(stream_event);
                if let Some(g) = guard.take() {
                    let _ = g.release().await;
                }
                return Ok(outcome);
            }
        }

        // 2c. Apply pre-dispatch enrichments.
        // Lookups are read-only, so we run them even in dry-run mode to ensure
        // rule evaluation produces the same verdict as an actual dispatch.
        if !self.enrichments.is_empty() {
            crate::enrichment::apply_enrichments(
                &mut action,
                &self.enrichments,
                &self.resource_lookups,
            )
            .await?;
        }

        // 2d. Template rendering.
        // If the action has a template profile, render it and merge into payload.
        // This runs before rule evaluation so rules see the rendered payload.
        if let Some(ref profile_name) = action.template {
            let (profile, scoped_templates) = self
                .template_render_snapshot(&action.namespace, &action.tenant, profile_name)
                .ok_or_else(|| {
                    GatewayError::TemplateRender(format!(
                        "template profile not found: {profile_name}"
                    ))
                })?;
            let payload_snapshot = action.payload.clone();
            let attachments_snapshot = action.attachments.clone();

            let rendered = tokio::task::spawn_blocking(move || {
                crate::template_engine::render_profile(
                    &profile,
                    &scoped_templates,
                    &payload_snapshot,
                    &attachments_snapshot,
                )
            })
            .await
            .map_err(|e| GatewayError::TemplateRender(format!("render task panicked: {e}")))??;

            crate::template_engine::merge_rendered_into_payload(&mut action.payload, &rendered)?;
            debug!(profile = profile_name, "template profile rendered");
        }

        // 3. Build the evaluation context and evaluate rules.
        let mut eval_ctx = EvalContext::new(&action, self.state.as_ref(), &self.environment)
            .with_now(self.clock.now());
        if let Some(ref emb) = self.embedding {
            eval_ctx = eval_ctx.with_embedding(Arc::clone(emb));
        }
        let wasm_counters = if self.wasm_runtime.is_some() {
            let counters = Arc::new(acteon_rules::WasmEvalCounters::default());
            eval_ctx = eval_ctx.with_wasm_counters(Arc::clone(&counters));
            Some(counters)
        } else {
            None
        };
        if let Some(ref wasm) = self.wasm_runtime {
            eval_ctx = eval_ctx.with_wasm_runtime(Arc::clone(wasm));
        }
        if let Some(tz) = self.default_timezone {
            eval_ctx = eval_ctx.with_timezone(tz);
        }
        let verdict = engine.evaluate(&eval_ctx).await?;

        // Propagate WASM counters to gateway metrics.
        if let Some(ref counters) = wasm_counters {
            self.metrics
                .add_wasm_invocations(counters.invocation_count());
            self.metrics.add_wasm_errors(counters.error_count());
        }

        info!(?verdict, "rule evaluation complete");

        // 3b. LLM guardrail check (skipped for already-denied/suppressed verdicts).
        let verdict = self.apply_llm_guardrail(&engine, &action, verdict).await;

        // 3c. In dry-run mode, return early with the verdict without executing.
        if dry_run {
            let would_be_provider = match &verdict {
                RuleVerdict::Reroute {
                    target_provider, ..
                } => target_provider.clone(),
                _ => action.provider.to_string(),
            };
            return Ok(ActionOutcome::DryRun {
                verdict: verdict.as_tag().to_owned(),
                matched_rule: matched_rule_name(&verdict),
                would_be_provider,
            });
        }

        // 3d. Silence check — if the action matches an active silence,
        //     short-circuit to the Silenced outcome before executing the
        //     verdict. This preserves the rule verdict in the audit record
        //     while preventing actual provider delivery.
        if let Some(silence_id) = self.check_silence(&action) {
            self.metrics.increment_silenced();
            let outcome = ActionOutcome::Silenced {
                silence_id,
                matched_rule: matched_rule_name(&verdict),
            };

            // Emit audit + stream events and release the lock, mirroring
            // the happy-path tail below. We intentionally do not call
            // `execute_action` or any verdict handler.
            if let Some(ref audit) = self.audit {
                let record = build_audit_record(
                    self.clock.now(),
                    event_id.clone(),
                    &action,
                    &verdict,
                    &outcome,
                    dispatched_at,
                    self.clock.monotonic().saturating_sub(start),
                    self.effective_audit_ttl(&action.namespace, &action.tenant)
                        .await,
                    self.audit_store_payload,
                    caller,
                );
                self.emit_audit_record(audit, record).await;
            }

            let stream_event = StreamEvent {
                id: event_id,
                timestamp: dispatched_at,
                event_type: StreamEventType::ActionDispatched {
                    outcome: sanitize_outcome(&outcome),
                    provider: action.provider.to_string(),
                },
                namespace: action.namespace.to_string(),
                tenant: action.tenant.to_string(),
                action_type: Some(action.action_type.clone()),
                action_id: Some(action.id.to_string()),
            };
            let _ = self.stream_tx.send(stream_event);

            if let Some(guard) = guard.take() {
                guard
                    .release()
                    .await
                    .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
            }

            info!(?outcome, "dispatch complete (silenced)");
            return Ok(outcome);
        }

        // 3e. Time interval gating — if the matched rule references
        //     `mute_time_intervals` or `active_time_intervals`, evaluate
        //     them against the current wall-clock time and short-circuit
        //     to `Muted` when the schedule says the rule should not fire
        //     right now.
        let ti_decision = self.check_time_intervals_with_rules(
            &engine,
            action.namespace.as_str(),
            action.tenant.as_str(),
            crate::audit_helpers::rule_name_for_lookup(&verdict).as_deref(),
            self.clock.now(),
        );
        if let Some(interval_name) = ti_decision.interval_name() {
            self.metrics.increment_muted();
            let outcome = ActionOutcome::Muted {
                interval: interval_name.to_owned(),
                reason: ti_decision.reason().to_owned(),
                matched_rule: matched_rule_name(&verdict),
            };

            if let Some(ref audit) = self.audit {
                let record = build_audit_record(
                    self.clock.now(),
                    event_id.clone(),
                    &action,
                    &verdict,
                    &outcome,
                    dispatched_at,
                    self.clock.monotonic().saturating_sub(start),
                    self.effective_audit_ttl(&action.namespace, &action.tenant)
                        .await,
                    self.audit_store_payload,
                    caller,
                );
                self.emit_audit_record(audit, record).await;
            }

            let stream_event = StreamEvent {
                id: event_id,
                timestamp: dispatched_at,
                event_type: StreamEventType::ActionDispatched {
                    outcome: sanitize_outcome(&outcome),
                    provider: action.provider.to_string(),
                },
                namespace: action.namespace.to_string(),
                tenant: action.tenant.to_string(),
                action_type: Some(action.action_type.clone()),
                action_id: Some(action.id.to_string()),
            };
            let _ = self.stream_tx.send(stream_event);

            if let Some(guard) = guard.take() {
                guard
                    .release()
                    .await
                    .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
            }

            info!(?outcome, "dispatch complete (muted by time interval)");
            return Ok(outcome);
        }

        // 3f. Compliance fail-closed (pre-execution intent record).
        //     In `sync_audit_writes` mode, durably record the INTENT to handle
        //     this action *before* any provider side effect. If the record
        //     cannot be persisted we abort here — nothing executes, so there
        //     is no unaudited or duplicated side effect (the genuine
        //     compliance guarantee). Other deployments are unaffected: they
        //     keep the single post-execution (async, best-effort) outcome
        //     record written in step 5.
        if self.sync_audit_writes()
            && let Some(ref audit) = self.audit
        {
            let intent = build_intent_audit_record(
                format!("{event_id}-intent"),
                &action,
                &verdict,
                dispatched_at,
                self.effective_audit_ttl(&action.namespace, &action.tenant)
                    .await,
                self.audit_store_payload,
                caller,
            );
            if let Err(e) = audit.record(intent).await {
                warn!(error = %e, "intent audit write failed — failing dispatch closed before execution");
                // Release the lock before aborting so a retry is not blocked
                // until the lock TTL. Nothing has executed, so there is no
                // side effect to reconcile.
                if let Some(g) = guard.take() {
                    let _ = g.release().await;
                }
                return Err(GatewayError::AuditWriteFailed(e.to_string()));
            }
        }

        // Fence a superseded/expired durable attempt before operational effects.
        if let Some(attempt) = admission {
            self.verify_dispatch_attempt(attempt).await?;
        }

        // 4. Handle the verdict.
        let outcome = match &verdict {
            RuleVerdict::Allow(_) => self.execute_action(&action, execution_admission).await,
            RuleVerdict::Deduplicate { ttl_seconds } => {
                self.handle_dedup(&action, *ttl_seconds, execution_admission)
                    .await?
            }
            RuleVerdict::Suppress(rule) | RuleVerdict::Deny(rule) => {
                self.metrics.increment_suppressed();
                ActionOutcome::Suppressed { rule: rule.clone() }
            }
            RuleVerdict::Reroute {
                rule: _,
                target_provider,
            } => {
                self.handle_reroute(&action, target_provider, execution_admission)
                    .await?
            }
            RuleVerdict::Throttle {
                rule,
                max_count,
                window_seconds,
            } => {
                self.handle_throttle(
                    &action,
                    rule,
                    *max_count,
                    *window_seconds,
                    execution_admission,
                )
                .await?
            }
            RuleVerdict::Modify { rule: _, changes } => {
                let mut modified = action.clone();
                json_patch::merge(&mut modified.payload, changes);
                self.execute_action(&modified, execution_admission).await
            }
            RuleVerdict::StateMachine {
                rule: _,
                state_machine,
                fingerprint_fields,
            } => {
                self.handle_state_machine(&action, state_machine, fingerprint_fields)
                    .await?
            }
            RuleVerdict::Group {
                rule: _,
                group_by,
                group_wait_seconds,
                group_interval_seconds,
                repeat_interval_seconds,
                max_group_size,
                template: _,
            } => {
                self.handle_group(
                    &action,
                    group_by,
                    *group_wait_seconds,
                    *group_interval_seconds,
                    *repeat_interval_seconds,
                    *max_group_size,
                )
                .await?
            }
            RuleVerdict::RequestApproval {
                rule,
                notify_provider,
                timeout_seconds,
                message,
            } => {
                self.handle_request_approval(
                    &action,
                    rule,
                    notify_provider,
                    *timeout_seconds,
                    message.as_deref(),
                )
                .await?
            }
            RuleVerdict::Chain { rule: _, chain } => {
                let plan = match admission {
                    Some(attempt) => {
                        Some(self.prepare_admitted_chain(attempt, &action, chain).await?)
                    }
                    None => None,
                };
                self.handle_chain(&action, chain, caller, plan.as_ref(), execution_admission)
                    .await?
            }
            RuleVerdict::Schedule { .. } if origin == DispatchOrigin::Scheduled => {
                self.execute_action(&action, execution_admission).await
            }
            RuleVerdict::Schedule {
                rule: _,
                delay_seconds,
            } => self.handle_schedule(&action, *delay_seconds).await?,
        };

        // 5. Emit audit record (sync when compliance requires it, async otherwise).
        if let Some(ref audit) = self.audit {
            let record = build_audit_record(
                self.clock.now(),
                event_id.clone(),
                &action,
                &verdict,
                &outcome,
                dispatched_at,
                self.clock.monotonic().saturating_sub(start),
                self.effective_audit_ttl(&action.namespace, &action.tenant)
                    .await,
                self.audit_store_payload,
                caller,
            );
            self.emit_audit_record(audit, record).await;
        }

        // 6. Emit SSE stream event (fire-and-forget; no-op if no subscribers).
        //    The outcome is sanitized to strip provider response bodies,
        //    headers, and HMAC-signed approval URLs before broadcasting.
        if !dry_run {
            let stream_event = StreamEvent {
                id: event_id,
                timestamp: dispatched_at,
                event_type: StreamEventType::ActionDispatched {
                    outcome: sanitize_outcome(&outcome),
                    provider: action.provider.to_string(),
                },
                namespace: action.namespace.to_string(),
                tenant: action.tenant.to_string(),
                action_type: Some(action.action_type.clone()),
                action_id: Some(action.id.to_string()),
            };
            let _ = self.stream_tx.send(stream_event);
        }

        // 7. Release the lock explicitly (any earlier exit released via
        //    `DispatchLockGuard`'s `Drop`).
        if let Some(guard) = guard.take() {
            guard
                .release()
                .await
                .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
        }

        info!(?outcome, "dispatch complete");

        Ok(outcome)
    }

    /// Dispatch a batch of actions in parallel, collecting results.
    ///
    /// Actions are processed concurrently up to the executor's concurrency limit.
    /// Results are returned in the same order as the input actions.
    pub async fn dispatch_batch(
        &self,
        actions: Vec<Action>,
        caller: Option<&Caller>,
    ) -> Vec<Result<ActionOutcome, GatewayError>> {
        self.dispatch_batch_inner(actions, caller, false).await
    }

    /// Dispatch a batch in dry-run mode.
    pub async fn dispatch_batch_dry_run(
        &self,
        actions: Vec<Action>,
        caller: Option<&Caller>,
    ) -> Vec<Result<ActionOutcome, GatewayError>> {
        self.dispatch_batch_inner(actions, caller, true).await
    }

    /// Inner batch dispatch implementation.
    async fn dispatch_batch_inner(
        &self,
        actions: Vec<Action>,
        caller: Option<&Caller>,
        dry_run: bool,
    ) -> Vec<Result<ActionOutcome, GatewayError>> {
        use futures::stream::{self, StreamExt};

        // Process actions in parallel with bounded concurrency.
        // The executor already has its own concurrency limits, so we use a
        // reasonable batch concurrency here (e.g., 32 concurrent dispatches).
        //
        // `buffered` (as opposed to `buffer_unordered`) still runs up to
        // BATCH_CONCURRENCY futures concurrently but yields their results
        // in the same order they were submitted. This ordering guarantee
        // is part of the public contract — callers (server API batch
        // dispatch, client SDKs, simulation harness) index the result
        // vector position-by-position against the input vector. See the
        // server-side test `dispatch_batch_results_preserve_input_order`
        // and the gateway-level regression test
        // `dispatch_batch_preserves_order_under_latency_skew`.
        const BATCH_CONCURRENCY: usize = 32;

        stream::iter(actions)
            .map(|action| self.dispatch_inner(action, caller, dry_run, DispatchOrigin::External))
            .buffered(BATCH_CONCURRENCY)
            .collect()
            .await
    }

    /// Resolve the LLM policy string for the given action and verdict.
    ///
    /// Resolution order (most specific wins):
    /// 1. Rule metadata `llm_policy` key (per-rule override)
    /// 2. `self.llm_policies[action.action_type]` (per-action-type override)
    /// 3. `self.llm_policy` (global default)
    fn resolve_llm_policy(
        &self,
        engine: &RuleEngine,
        action: &Action,
        verdict: &RuleVerdict,
    ) -> String {
        // 1. Check rule metadata for llm_policy.
        if let Some(rule_name) = verdict.rule_name()
            && let Some(rule) = engine.rule_by_name(rule_name)
            && let Some(policy) = rule.metadata.get("llm_policy")
        {
            return policy.clone();
        }

        // 2. Check per-action-type policy map.
        if let Some(policy) = self.llm_policies.get(&action.action_type) {
            return policy.clone();
        }

        // 3. Global default.
        self.llm_policy.clone()
    }

    /// Apply the optional LLM guardrail to a verdict.
    ///
    /// Skips the LLM call if no evaluator is configured or if the verdict
    /// is already `Deny` or `Suppress`. On error, behaviour depends on
    /// `llm_fail_open`.
    #[instrument(name = "gateway.llm_guardrail", skip_all)]
    async fn apply_llm_guardrail(
        &self,
        engine: &RuleEngine,
        action: &Action,
        verdict: RuleVerdict,
    ) -> RuleVerdict {
        let Some(ref llm) = self.llm_evaluator else {
            return verdict;
        };

        // Skip LLM evaluation for already-denied/suppressed actions.
        if matches!(verdict, RuleVerdict::Deny(_) | RuleVerdict::Suppress(_)) {
            return verdict;
        }

        let policy = self.resolve_llm_policy(engine, action, &verdict);

        match llm.evaluate(action, &policy).await {
            Ok(response) => {
                if response.allowed {
                    self.metrics.increment_llm_guardrail_allowed();
                    verdict
                } else {
                    self.metrics.increment_llm_guardrail_denied();
                    info!(reason = %response.reason, "LLM guardrail denied action");
                    RuleVerdict::Deny(format!("LLM guardrail: {}", response.reason))
                }
            }
            Err(e) => {
                self.metrics.increment_llm_guardrail_errors();
                if self.llm_fail_open {
                    warn!(error = %e, "LLM guardrail error (fail-open), allowing action");
                    verdict
                } else {
                    warn!(error = %e, "LLM guardrail error (fail-closed), denying action");
                    RuleVerdict::Deny(format!("LLM guardrail unavailable: {e}"))
                }
            }
        }
    }
}
