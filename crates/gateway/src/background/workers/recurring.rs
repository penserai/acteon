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
    #[allow(clippy::too_many_lines)]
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
        debug!(worker = "recurring_due", horizon, records = counts.records,
            examined = counts.examined, pages = counts.pages,
            backend_requests = counts.backend_requests, complete = counts.traversal_complete,
            exhausted = ?counts.exhausted, "recurring due-index turn");

        if due_keys.is_empty() {
            return Ok(());
        }

        let claim_ttl = self.config.recurring_claim_ttl();
        let mut dispatched = 0u32;
        let mut skipped = 0u32;

        for key in due_keys {
            // Parse namespace:tenant:pending_recurring:recurring_id
            let parts: Vec<&str> = key.splitn(4, ':').collect();
            if parts.len() < 4 {
                // Malformed pending key is a genuine error — counts as
                // a recurring error so dashboards catch it. The key
                // parse is the worker's first sanity check and
                // failure here means the state store is corrupt or
                // under-version.
                warn!(key = %key, "invalid pending recurring key format");
                self.metrics.increment_recurring_errors();
                continue;
            }
            let namespace = parts[0];
            let tenant = parts[1];
            let recurring_id = parts[3];

            // Atomically claim this recurring action to prevent double-dispatch.
            let claim_key = StateKey::new(
                namespace,
                tenant,
                KeyKind::RecurringAction,
                format!("{recurring_id}:claim"),
            );
            let claimed = self
                .state
                .check_and_set(&claim_key, "claimed", Some(claim_ttl))
                .await?;
            if !claimed {
                // Another replica grabbed this occurrence first. Normal
                // behavior under multi-replica CAS contention — record
                // it as a skip so capacity dashboards can show the
                // ratio, but don't treat it as an error.
                debug!(recurring_id = %recurring_id, "recurring action already claimed by another instance");
                self.metrics.increment_recurring_skipped();
                skipped += 1;
                continue;
            }

            // Load the recurring action data.
            let rec_key = StateKey::new(namespace, tenant, KeyKind::RecurringAction, recurring_id);
            let Some(raw_str) = self.state.get(&rec_key).await? else {
                // Already deleted, clean up pending key.
                let pending_key =
                    StateKey::new(namespace, tenant, KeyKind::PendingRecurring, recurring_id);
                acteon_state::remove_pending_recurring(self.state.as_ref(), &pending_key).await?;
                continue;
            };

            let data_str = match self.decrypt_state_value(&raw_str) {
                Ok(v) => v,
                Err(e) => {
                    // Encrypted state couldn't be opened — wrong
                    // master key, corrupt ciphertext, or key rotation
                    // in progress without re-encryption. Operators
                    // must notice this; bump the error counter so
                    // the Grafana error-rate alert fires.
                    warn!(recurring_id = %recurring_id, error = %e, "failed to decrypt recurring action data");
                    self.metrics.increment_recurring_errors();
                    continue;
                }
            };

            let Ok(recurring) = serde_json::from_str::<acteon_core::RecurringAction>(&data_str)
            else {
                // Stored JSON doesn't match the current
                // `RecurringAction` schema. Either a malformed write
                // got through or we're running a binary older than
                // the state it's reading. Either way, an operator
                // needs to see it.
                warn!(recurring_id = %recurring_id, "failed to deserialize recurring action");
                self.metrics.increment_recurring_errors();
                continue;
            };

            // Validate the action is still eligible for dispatch.
            let should_skip =
                !recurring.enabled || recurring.ends_at.is_some_and(|ends| ends <= now);

            if should_skip {
                debug!(
                    recurring_id = %recurring_id,
                    enabled = recurring.enabled,
                    "skipping ineligible recurring action"
                );
                // Remove from pending index so it won't be re-polled.
                let pending_key =
                    StateKey::new(namespace, tenant, KeyKind::PendingRecurring, recurring_id);
                acteon_state::remove_pending_recurring(self.state.as_ref(), &pending_key).await?;
                self.metrics.increment_recurring_skipped();
                skipped += 1;
                continue;
            }

            // Idempotency check: if last_executed_at is very close to now,
            // skip to avoid double-dispatch (addresses security review R1).
            if let Some(last) = recurring.last_executed_at {
                let gap = (now - last).num_seconds();
                if gap < 5 {
                    debug!(
                        recurring_id = %recurring_id,
                        last_executed_secs_ago = gap,
                        "skipping recently-executed recurring action"
                    );
                    self.metrics.increment_recurring_skipped();
                    skipped += 1;
                    continue;
                }
            }

            // Advance the schedule to the next occurrence BEFORE handing off
            // the dispatch. The dispatch (consumer-side) can outlive the
            // claim lease — a chain, an approval, or a slow webhook — and until
            // the consumer re-indexes after it returns, this occurrence stays
            // "due" with a stale `last_executed_at`. A poll in that window
            // would re-claim (the TTL has lapsed) and dispatch the SAME
            // occurrence again. Re-arming the index here moves the entry past
            // `now`, so only genuinely-later occurrences can re-fire; the
            // consumer still performs the authoritative state update after
            // dispatch (and removes the entry if the action becomes inactive).
            // Missed occurrences are not backfilled, matching the contract —
            // and unlike a delete-before-dispatch, a consumer crash leaves the
            // action armed for its next occurrence rather than stranded.
            let pending_key =
                StateKey::new(namespace, tenant, KeyKind::PendingRecurring, recurring_id);
            // Re-arm ONLY if the action remains active after THIS dispatch,
            // mirroring the consumer's post-dispatch `still_active` check but
            // using the pre-increment count + 1 (this dispatch is the
            // `execution_count + 1`-th). Without the max/ends bound, a consumer
            // crash on the final occurrence would leave a post-final entry
            // armed and over-fire it once; with it, the final occurrence drops
            // the index so nothing further can be polled.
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
                // Re-arming an entry that is already in the index leaves the
                // active count unchanged (the helper only counts true
                // insertions).
                acteon_state::set_pending_recurring(
                    self.state.as_ref(),
                    &pending_key,
                    next.timestamp_millis(),
                )
                .await?;
            } else {
                // No further occurrence (exhausted, past ends_at, at max, or
                // unparsable) — drop it from the index.
                acteon_state::remove_pending_recurring(self.state.as_ref(), &pending_key).await?;
            }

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
                return Ok(());
            }
            // The worker has successfully handed this occurrence to the
            // consumer; the consumer increments `recurring_dispatched` once the
            // action actually fires. The gap between the two is the in-flight /
            // stuck depth (issue #122).
            self.metrics.increment_recurring_events_emitted();
            dispatched += 1;
        }

        if dispatched > 0 || skipped > 0 {
            debug!(dispatched, skipped, "processed recurring actions");
        }

        Ok(())
    }
}
