use acteon_state::DueIndex;
use tracing::{debug, warn};

use super::super::{BackgroundProcessor, ChainAdvanceEvent};

impl BackgroundProcessor {
    /// Scan for pending chains and emit advance events.
    ///
    /// Uses the chain-ready index for efficient O(log N + M) lookups instead
    /// of scanning all pending chain keys.
    pub(crate) async fn advance_pending_chains(
        &mut self,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let Some(tx) = self.chain_advance_tx.clone() else {
            return Ok(());
        };

        let horizon = *self
            .chain_ready_horizon
            .get_or_insert_with(|| self.clock.now().timestamp_millis());
        let state = &self.state;
        let mut tick = self.chain_ready_scan.tick(self.config.recovery_budget)?;
        let mut ready_keys = Vec::new();
        loop {
            let row = tokio::select! {
                biased;
                () = self.shutdown.cancelled() => break,
                result = tick.next(|after, limit| async move {
                    state.scan_due_page_bounded(DueIndex::ChainReady, horizon, after.as_deref(), limit).await
                }) => result?,
            };
            let Some((key, _)) = row else { break };
            ready_keys.push(key);
        }
        let counts = tick.stats();
        if counts.traversal_complete {
            self.chain_ready_horizon = None;
        }
        debug!(worker = "chain_ready", horizon, records = counts.records,
            examined = counts.examined, pages = counts.pages,
            backend_requests = counts.backend_requests, complete = counts.traversal_complete,
            exhausted = ?counts.exhausted, "chain ready-index turn");

        if ready_keys.is_empty() {
            return Ok(());
        }

        debug!(count = ready_keys.len(), "checking ready chains");

        for key in ready_keys {
            // Parse namespace:tenant:pending_chains:chain_id from the canonical key.
            let parts: Vec<&str> = key.splitn(4, ':').collect();
            if parts.len() < 4 {
                warn!(key = %key, "invalid chain ready key format");
                continue;
            }

            let event = ChainAdvanceEvent {
                namespace: parts[0].to_string(),
                tenant: parts[1].to_string(),
                chain_id: parts[3].to_string(),
            };

            if tx.send(event).await.is_err() {
                warn!("chain advance event channel closed");
                return Ok(());
            }
        }

        Ok(())
    }
}
