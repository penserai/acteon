use std::sync::Arc;

use tracing::{debug, info, warn};

use acteon_state::KeyKind;

use super::super::BackgroundProcessor;
use crate::task_engine::{TaskEngine, TaskScope, decode_persisted_task};

impl BackgroundProcessor {
    /// Replay terminal A2A task audits that were missed while the audit store
    /// was unavailable. Task rows hold the authoritative terminal state; the
    /// task engine derives a stable audit receipt from that state.
    pub(crate) async fn reconcile_task_terminal_audits(
        &mut self,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let Some(audit) = &self.audit else {
            return Ok(());
        };
        let engine = TaskEngine::new(self.state.clone())
            .with_clock(self.clock.clone())
            .with_audit(Arc::clone(audit));
        let state = &self.state;
        let started = tokio::time::Instant::now();
        let mut tick = self.task_audit_scan.tick(self.config.recovery_budget)?;
        let mut first_error = None;
        let mut repaired = 0;
        loop {
            let row = tokio::select! {
                biased;
                () = self.shutdown.cancelled() => break,
                result = tick.next(|after, limit| async move {
                    state.scan_keys_by_kind_page_bounded(KeyKind::A2aTask, after.as_deref(), limit).await
                }) => result?,
            };
            let Some((key, _)) = row else {
                break;
            };
            match engine.reconcile_terminal_audit_key(&key).await {
                Ok(done) => repaired += usize::from(done),
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        let counts = tick.stats();
        debug!(worker = "task_terminal_audit", repaired, elapsed_ms = started.elapsed().as_millis(), records = counts.records,
            examined = counts.examined, pages = counts.pages, backend_requests = counts.backend_requests,
            exhausted = ?counts.exhausted, complete = counts.traversal_complete,
            cancelled = self.shutdown.is_cancelled(), "task audit repair turn");
        if let Some(error) = first_error {
            return Err(error.into());
        }
        Ok(())
    }

    /// Run the stale-task reaper.
    ///
    /// Traverses bounded A2A task pages and transitions each **stale** task —
    /// one sitting in a non-terminal state past its `working_ttl_ms`
    /// without recorded progress — to `Failed`. A zombie task that no
    /// producer is advancing would otherwise stay non-terminal
    /// forever; `Task::is_stale_at` already reports it as stale on
    /// read, and this worker makes that verdict durable.
    ///
    /// Each candidate is re-checked for staleness inside the task
    /// engine's compare-and-swap (see `TaskEngine::fail_if_stale`), so
    /// a task that recorded progress between the scan and the write is
    /// left untouched.
    pub(crate) async fn run_stale_task_reaper(
        &mut self,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let mut engine = TaskEngine::new(self.state.clone()).with_clock(self.clock.clone());
        if let Some(audit) = &self.audit {
            engine = engine.with_audit(Arc::clone(audit));
        }
        if let Some(tx) = &self.stream_tx {
            engine = engine.with_stream_tx(tx.clone());
        }
        let state = &self.state;
        let started = tokio::time::Instant::now();
        let mut tick = self.stale_task_scan.tick(self.config.recovery_budget)?;

        let mut reaped = 0u64;
        let mut errors = 0u64;

        loop {
            let row = tokio::select! {
                biased;
                () = self.shutdown.cancelled() => break,
                result = tick.next(|after, limit| async move {
                    state.scan_keys_by_kind_page_bounded(KeyKind::A2aTask, after.as_deref(), limit).await
                }) => result?,
            };
            let Some((key, raw_value)) = row else {
                break;
            };
            // Rows may be legacy raw Tasks or private durable envelopes.
            let task = match decode_persisted_task(&raw_value) {
                Ok(t) => t,
                Err(e) => {
                    warn!(key = %key, error = %e, "stale-task reaper: skipping malformed task row");
                    continue;
                }
            };
            // Cheap pre-filter on the scanned snapshot; the engine
            // re-checks against the fresh row before it commits.
            let now = self.clock.now();
            if !task.is_stale_at(now) {
                continue;
            }
            let scope = TaskScope::new(&task.namespace, &task.tenant);
            if scope.task_key(&task.id).canonical() != key {
                warn!(%key, "stale-task reaper: invalid task identity retained for repair");
                continue;
            }
            match engine.fail_if_stale(&scope, &task.id, now).await {
                Ok(Some(t)) => {
                    reaped += 1;
                    self.metrics.increment_stale_tasks_reaped();
                    info!(
                        namespace = %t.namespace,
                        tenant = %t.tenant,
                        task_id = %t.id,
                        "stale-task reaper: task failed (exceeded working TTL)"
                    );
                }
                Ok(None) => {
                    // Recorded progress or reached a terminal state
                    // between the scan and the commit — leave it.
                }
                Err(e) => {
                    warn!(
                        namespace = %task.namespace,
                        tenant = %task.tenant,
                        task_id = %task.id,
                        error = %e,
                        "stale-task reaper: error failing stale task"
                    );
                    errors += 1;
                    self.metrics.increment_stale_task_reaper_errors();
                }
            }
        }

        let counts = tick.stats();
        debug!(worker = "stale_task", reaped, errors, elapsed_ms = started.elapsed().as_millis(), records = counts.records,
            examined = counts.examined, pages = counts.pages, backend_requests = counts.backend_requests,
            exhausted = ?counts.exhausted, complete = counts.traversal_complete,
            cancelled = self.shutdown.is_cancelled(), "stale-task reaper turn");

        Ok(())
    }
}
