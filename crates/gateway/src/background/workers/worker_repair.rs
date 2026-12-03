//! One canonical traversal repairs both worker indexes and result handoffs.
use acteon_state::{
    KeyKind,
    scan::{ScanBudget, ScanProgress},
};
use tokio_util::sync::CancellationToken;

use super::super::BackgroundProcessor;
use crate::{
    Gateway, GatewayError,
    task_queue::{QUEUE_LEASED_KIND, QUEUE_PENDING_KIND, WORKER_TASK_KIND},
    workflow::WORKFLOW_EXEC_KIND,
};

impl BackgroundProcessor {
    pub(crate) async fn reconcile_worker_and_workflow_repairs(
        &mut self,
    ) -> Result<(), GatewayError> {
        let Some(gateway) = &self.gateway else {
            return Ok(());
        };
        let mut first_error = None;
        for (kind, progress) in [
            (WORKER_TASK_KIND, &mut self.worker_repair_scan),
            (QUEUE_PENDING_KIND, &mut self.worker_pending_scan),
            (QUEUE_LEASED_KIND, &mut self.worker_leased_scan),
            (WORKFLOW_EXEC_KIND, &mut self.workflow_repair_scan),
        ] {
            if let Err(error) = sweep(
                gateway,
                progress,
                kind,
                self.config.recovery_budget,
                &self.shutdown,
            )
            .await
            {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}

async fn sweep(
    gateway: &Gateway,
    progress: &mut ScanProgress,
    kind: &str,
    budget: ScanBudget,
    stop: &CancellationToken,
) -> Result<(), GatewayError> {
    let started = tokio::time::Instant::now();
    let mut tick = progress.tick(budget)?;
    let mut first_error = None;
    let mut repaired = 0;
    loop {
        let row = tokio::select! {
            biased;
            () = stop.cancelled() => break,
            result = tick.next(|after, limit| async move {
                gateway.state.scan_keys_by_kind_page_bounded(KeyKind::Custom(kind.into()), after.as_deref(), limit).await
            }) => result?,
        };
        let Some((key, _)) = row else {
            break;
        };
        let result = if kind == WORKER_TASK_KIND {
            repair_record(gateway, &key).await
        } else if kind == WORKFLOW_EXEC_KIND {
            Box::pin(gateway.repair_workflow_discovery_key(&key))
                .await
                .map(usize::from)
        } else {
            gateway.prune_worker_index_key(kind, &key).await.map(|()| 0)
        };
        match result {
            Ok(count) => repaired += count,
            Err(error) => {
                tracing::warn!(%error, %key, "worker repair failed; other records continue");
                first_error.get_or_insert(error);
            }
        }
    }
    let counts = tick.stats();
    tracing::debug!(worker = "worker_repair", kind, repaired, records = counts.records,
        examined = counts.examined, pages = counts.pages, backend_requests = counts.backend_requests,
        exhausted = ?counts.exhausted, complete = counts.traversal_complete,
        elapsed_ms = started.elapsed().as_millis(), cancelled = stop.is_cancelled(), "worker repair turn");
    first_error.map_or(Ok(()), Err)
}

async fn repair_record(gateway: &Gateway, canonical: &str) -> Result<usize, GatewayError> {
    // Index failure cannot suppress a result handoff for the same record.
    let index = gateway.repair_worker_task_indexes_key(canonical).await;
    let handoff = Box::pin(gateway.repair_worker_handoff_key(canonical)).await;
    Ok(usize::from(index?) + usize::from(handoff?))
}
