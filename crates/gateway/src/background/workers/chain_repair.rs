use acteon_state::{
    KeyKind,
    scan::{ScanBudget, ScanProgress},
};
use tokio_util::sync::CancellationToken;

use super::super::BackgroundProcessor;
use crate::{Gateway, GatewayError};

impl BackgroundProcessor {
    pub(crate) async fn reconcile_chain_repairs(&mut self) -> Result<(), GatewayError> {
        let Some(gateway) = &self.gateway else {
            return Ok(());
        };
        let canonical = sweep(
            gateway,
            &mut self.chain_recovery.canonical,
            KeyKind::Chain,
            self.config.recovery_budget,
            &self.shutdown,
        )
        .await;
        let hints = sweep(
            gateway,
            &mut self.chain_recovery.legacy_hints,
            KeyKind::PendingChains,
            self.config.recovery_budget,
            &self.shutdown,
        )
        .await;
        let tickets = self.audit_chain_repair_tickets().await;
        canonical?;
        hints?;
        tickets
    }
}

async fn sweep(
    gateway: &Gateway,
    progress: &mut ScanProgress,
    kind: KeyKind,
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
            result = tick.next(|after, limit| {
                let kind = kind.clone();
                async move {
                    gateway.state.scan_keys_by_kind_page_bounded(kind, after.as_deref(), limit).await
                }
            }) => result?,
        };
        let Some((key, _)) = row else {
            break;
        };
        let result = if kind == KeyKind::Chain {
            Box::pin(gateway.repair_chain_record(&key))
                .await
                .map(|result| result.repaired)
        } else {
            gateway.repair_pending_chain_hint(&key).await.map(|()| 0)
        };
        match result {
            Ok(count) => repaired += count,
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    let counts = tick.stats();
    tracing::debug!(worker = "chain_repair", kind = %kind, records = counts.records,
        examined = counts.examined, pages = counts.pages, backend_requests = counts.backend_requests,
        migration_pages = counts.migration_pages, complete = counts.traversal_complete,
        exhausted = ?counts.exhausted, cancelled = stop.is_cancelled(), repaired,
        elapsed_ms = started.elapsed().as_millis(), "chain recovery scan turn");
    first_error.map_or(Ok(()), Err)
}
