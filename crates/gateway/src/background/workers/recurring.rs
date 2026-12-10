use tracing::{debug, info, warn};

use acteon_state::{DueIndex, KeyKind, StateKey, recurring_active_counter_key};

use super::super::{BackgroundProcessor, RecurringActionDueEvent};

/// Number of recurring ticks between reconciliation traversals of the
/// pending-recurring index. On every other tick the `recurring_active` gauge is
/// refreshed from an O(1) read of the durable counter
/// (`recurring_active_counter_key`), which is maintained incrementally on each
/// index mutation. This removes the per-tick `scan_keys_by_kind` that, on
/// `DynamoDB`, was an unbounded full-table `Scan` whose RCU cost scaled with the
/// entire keyspace rather than the recurring workload (issue #118).
///
/// Tick 0 starts a reconciliation, so small populations seed the counter at
/// startup. Large populations continue from an opaque backend cursor on each
/// subsequent tick until complete. Only then is the counter replaced with the
/// accumulated truth. The next traversal starts after the configured cadence.
const RECURRING_RECONCILE_EVERY_N_TICKS: u64 = 60;

impl BackgroundProcessor {
    /// Refresh the `recurring_active` gauge. Called once per recurring tick
    /// before dispatching due actions, so the gauge reflects the steady-state
    /// number of scheduled recurring actions even when nothing is due.
    ///
    /// Most ticks read the maintained durable counter (O(1) on every backend).
    /// Every [`RECURRING_RECONCILE_EVERY_N_TICKS`] ticks (and at startup) it
    /// starts an authoritative traversal. Each scheduling turn is constrained
    /// by the shared recovery record/page/time budget.
    pub(crate) async fn refresh_recurring_active_gauge(&mut self) {
        let tick = self.recurring_tick_count;
        self.recurring_tick_count = self.recurring_tick_count.wrapping_add(1);
        if self.recurring_reconcile_active || tick.is_multiple_of(RECURRING_RECONCILE_EVERY_N_TICKS)
        {
            self.recurring_reconcile_active = true;
            let state = &self.state;
            match self
                .recurring_reconcile_scan
                .tick(self.config.recovery_budget)
            {
                Ok(mut scan) => {
                    loop {
                        match scan
                            .next(|after, limit| async move {
                                state
                                    .scan_keys_by_kind_page_bounded(
                                        KeyKind::PendingRecurring,
                                        after.as_deref(),
                                        limit,
                                    )
                                    .await
                            })
                            .await
                        {
                            Ok(Some(_)) => {
                                self.recurring_reconcile_count =
                                    self.recurring_reconcile_count.saturating_add(1);
                            }
                            Ok(None) => break,
                            Err(error) => {
                                debug!(%error, "failed to reconcile recurring_active gauge");
                                break;
                            }
                        }
                    }
                    let counts = scan.stats();
                    if counts.traversal_complete {
                        let count = self.recurring_reconcile_count;
                        if let Err(error) = self
                            .state
                            .set(&recurring_active_counter_key(), &count.to_string(), None)
                            .await
                        {
                            debug!(%error, "failed to persist reconciled recurring_active counter");
                        }
                        self.metrics
                            .set_recurring_active(u64::try_from(count).unwrap_or(u64::MAX));
                        self.recurring_reconcile_count = 0;
                        self.recurring_reconcile_active = false;
                        return;
                    }
                }
                Err(error) => {
                    debug!(%error, "invalid recurring reconciliation budget");
                }
            }
        }

        // Until the traversal completes, publish the incrementally maintained
        // value rather than a partial population count.
        match self.state.get(&recurring_active_counter_key()).await {
            Ok(Some(v)) => {
                if let Ok(n) = v.parse::<i64>() {
                    self.metrics
                        .set_recurring_active(u64::try_from(n.max(0)).unwrap_or(0));
                }
            }
            // Counter not yet materialized (no recurring action ever created).
            // Leave the gauge at its prior value; the next reconcile seeds it.
            Ok(None) => {}
            Err(e) => {
                debug!(error = %e, "failed to read recurring_active counter");
            }
        }
    }
}

impl BackgroundProcessor {
    /// Process recurring actions that are due for dispatch.
    ///
    /// Uses the timeout index to efficiently find expired `PendingRecurring`
    /// keys, loads the corresponding `RecurringAction` data, validates it is
    /// still active, and emits dispatch events.
    ///
    /// Uses an atomic claim key (`check_and_set`) to prevent double-dispatch
    /// when multiple server instances poll concurrently.
    ///
    /// After dispatch, computes the next occurrence and re-indexes the action.
    /// If the action has expired (`ends_at` in the past) or is disabled, it is
    /// removed from the pending index without dispatching.
    pub(crate) async fn process_recurring_actions(
        &mut self,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let Some(tx) = self.recurring_action_tx.clone() else {
            return Ok(());
        };

        // Refresh the active gauge first so it stays current even when no
        // recurring actions are due in this tick.
        self.refresh_recurring_active_gauge().await;

        let now = self.clock.now();
        let due_keys = self.collect_due_recurring_keys(now).await?;
        if due_keys.is_empty() {
            return Ok(());
        }

        let claim_ttl = self.config.recurring_claim_ttl();
        let mut dispatched = 0u32;
        let mut skipped = 0u32;

        for key in due_keys {
            match self
                .process_single_due_recurring(&key, now, claim_ttl, &tx)
                .await?
            {
                RecurringStepOutcome::Dispatched => dispatched += 1,
                RecurringStepOutcome::Skipped => skipped += 1,
                RecurringStepOutcome::Ignored => {}
                RecurringStepOutcome::ChannelClosed => return Ok(()),
            }
        }

        if dispatched > 0 || skipped > 0 {
            debug!(dispatched, skipped, "processed recurring actions");
        }

        Ok(())
    }

    async fn collect_due_recurring_keys(
        &mut self,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<Vec<String>, Box<dyn std::error::Error + Send + Sync>> {
        let horizon = *self
            .recurring_due_horizon
            .get_or_insert_with(|| now.timestamp_millis());
        let state = &self.state;
        let mut tick = self.recurring_due_scan.tick(self.config.recovery_budget)?;
        let mut due_keys = Vec::new();
        loop {
            let row = tokio::select! {
                biased;
                () = self.shutdown.cancelled() => break,
                result = tick.next(|after, limit| async move {
                    state.scan_due_page_bounded(DueIndex::Timeout, horizon, after.as_deref(), limit).await
                }) => result?,
            };
            let Some((key, _)) = row else { break };
            if key.contains(":pending_recurring:") {
                due_keys.push(key);
            }
        }
        let counts = tick.stats();
        if counts.traversal_complete {
            self.recurring_due_horizon = None;
        }
        debug!(
            worker = "recurring_due",
            horizon,
            records = counts.records,
            examined = counts.examined,
            pages = counts.pages,
            backend_requests = counts.backend_requests,
            complete = counts.traversal_complete,
            exhausted = ?counts.exhausted,
            "recurring due-index turn"
        );
        Ok(due_keys)
    }

    async fn process_single_due_recurring(
        &self,
        key: &str,
        now: chrono::DateTime<chrono::Utc>,
        claim_ttl: std::time::Duration,
        tx: &tokio::sync::mpsc::Sender<RecurringActionDueEvent>,
    ) -> Result<RecurringStepOutcome, Box<dyn std::error::Error + Send + Sync>> {
        let parts: Vec<&str> = key.splitn(4, ':').collect();
        if parts.len() < 4 {
            warn!(key = %key, "invalid pending recurring key format");
            self.metrics.increment_recurring_errors();
            return Ok(RecurringStepOutcome::Ignored);
        }
        let (namespace, tenant, recurring_id) = (parts[0], parts[1], parts[3]);

        let claim_key = StateKey::new(
            namespace,
            tenant,
            KeyKind::RecurringAction,
            format!("{recurring_id}:claim"),
        );
        if !self
            .state
            .check_and_set(&claim_key, "claimed", Some(claim_ttl))
            .await?
        {
            debug!(recurring_id = %recurring_id, "recurring action already claimed by another instance");
            self.metrics.increment_recurring_skipped();
            return Ok(RecurringStepOutcome::Skipped);
        }

        let Some(recurring) = self
            .load_recurring_action(namespace, tenant, recurring_id)
            .await?
        else {
            return Ok(RecurringStepOutcome::Ignored);
        };

        let pending_key = StateKey::new(namespace, tenant, KeyKind::PendingRecurring, recurring_id);
        if !recurring.enabled || recurring.ends_at.is_some_and(|ends| ends <= now) {
            debug!(
                recurring_id = %recurring_id,
                enabled = recurring.enabled,
                "skipping ineligible recurring action"
            );
            acteon_state::remove_pending_recurring(self.state.as_ref(), &pending_key).await?;
            self.metrics.increment_recurring_skipped();
            return Ok(RecurringStepOutcome::Skipped);
        }

        if let Some(last) = recurring.last_executed_at {
            let gap = (now - last).num_seconds();
            if gap < 5 {
                debug!(
                    recurring_id = %recurring_id,
                    last_executed_secs_ago = gap,
                    "skipping recently-executed recurring action"
                );
                self.metrics.increment_recurring_skipped();
                return Ok(RecurringStepOutcome::Skipped);
            }
        }

        self.rearm_or_drop_recurring_index(&pending_key, &recurring, now)
            .await?;

        info!(
            recurring_id = %recurring_id,
            namespace = %namespace,
            tenant = %tenant,
            cron_expr = %recurring.cron_expr,
            "dispatching recurring action"
        );

        let event = RecurringActionDueEvent {
            namespace: namespace.to_string(),
            tenant: tenant.to_string(),
            recurring_id: recurring_id.to_string(),
            recurring_action: recurring,
        };
        if tx.send(event).await.is_err() {
            warn!("recurring action event channel closed");
            return Ok(RecurringStepOutcome::ChannelClosed);
        }
        self.metrics.increment_recurring_events_emitted();
        Ok(RecurringStepOutcome::Dispatched)
    }

    async fn load_recurring_action(
        &self,
        namespace: &str,
        tenant: &str,
        recurring_id: &str,
    ) -> Result<Option<acteon_core::RecurringAction>, Box<dyn std::error::Error + Send + Sync>>
    {
        let rec_key = StateKey::new(namespace, tenant, KeyKind::RecurringAction, recurring_id);
        let Some(raw_str) = self.state.get(&rec_key).await? else {
            let pending_key =
                StateKey::new(namespace, tenant, KeyKind::PendingRecurring, recurring_id);
            acteon_state::remove_pending_recurring(self.state.as_ref(), &pending_key).await?;
            return Ok(None);
        };
        let data_str = match self.decrypt_state_value(&raw_str) {
            Ok(v) => v,
            Err(e) => {
                warn!(recurring_id = %recurring_id, error = %e, "failed to decrypt recurring action data");
                self.metrics.increment_recurring_errors();
                return Ok(None);
            }
        };
        let Ok(recurring) = serde_json::from_str::<acteon_core::RecurringAction>(&data_str) else {
            warn!(recurring_id = %recurring_id, "failed to deserialize recurring action");
            self.metrics.increment_recurring_errors();
            return Ok(None);
        };
        Ok(Some(recurring))
    }

    async fn rearm_or_drop_recurring_index(
        &self,
        pending_key: &StateKey,
        recurring: &acteon_core::RecurringAction,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let rearm_to = acteon_core::validate_cron_expr(&recurring.cron_expr)
            .ok()
            .and_then(|cron| {
                acteon_core::validate_timezone(&recurring.timezone)
                    .ok()
                    .and_then(|tz| acteon_core::next_occurrence(&cron, tz, &now))
            })
            .filter(|next| {
                recurring.ends_at.is_none_or(|ends| *next <= ends)
                    && recurring
                        .max_executions
                        .is_none_or(|max| recurring.execution_count + 1 < max)
            });
        if let Some(next) = rearm_to {
            acteon_state::set_pending_recurring(
                self.state.as_ref(),
                pending_key,
                next.timestamp_millis(),
            )
            .await?;
        } else {
            acteon_state::remove_pending_recurring(self.state.as_ref(), pending_key).await?;
        }
        Ok(())
    }
}

enum RecurringStepOutcome {
    Dispatched,
    Skipped,
    Ignored,
    ChannelClosed,
}
