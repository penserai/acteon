use acteon_state::KeyKind;

use super::super::BackgroundProcessor;
use crate::GatewayError;

impl BackgroundProcessor {
    pub(crate) async fn sync_groups_from_store_bounded(&mut self) -> Result<(), GatewayError> {
        let started = tokio::time::Instant::now();
        let state = &self.state;
        let manager = &self.group_manager;
        let encryptor = self.payload_encryptor.as_deref();
        let mut tick = self.group_sync_scan.tick(self.config.recovery_budget)?;
        loop {
            let entry = tokio::select! {
                biased;
                () = self.shutdown.cancelled() => break,
                result = tick.next(|after, limit| async move {
                    state.scan_keys_by_kind_page_bounded(KeyKind::Group, after.as_deref(), limit).await
                }) => result?,
            };
            let Some((key, raw)) = entry else { break };
            if let Some(group) = manager.decode_sync_record(&key, raw, encryptor) {
                self.group_sync_snapshot
                    .insert(group.group_key.clone(), group);
            } else {
                tracing::warn!(%key, "group sync: failed to parse group record");
            }
        }
        let counts = tick.stats();
        if counts.traversal_complete {
            manager.replace_sync_snapshot(std::mem::take(&mut self.group_sync_snapshot));
        }
        tracing::debug!(worker = "group_sync", records = counts.records,
            examined = counts.examined, pages = counts.pages,
            backend_requests = counts.backend_requests, complete = counts.traversal_complete,
            exhausted = ?counts.exhausted, cancelled = self.shutdown.is_cancelled(),
            elapsed_ms = started.elapsed().as_millis(), "group cache sync turn");
        Ok(())
    }
}
