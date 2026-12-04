use tokio::sync::mpsc;
use tracing::{debug, warn};

use acteon_state::{KeyKind, StateKey};

use crate::gateway::ApprovalRecord;

use super::super::{ApprovalRetryEvent, BackgroundProcessor};

impl BackgroundProcessor {
    /// Run periodic cleanup tasks, including approval notification retry sweep.
    #[allow(clippy::too_many_lines)]
    pub(crate) async fn run_cleanup(
        &mut self,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        // Run independent repairs even if another worker's storage operation fails.
        let scheduled = if self.config.enable_scheduled_actions {
            self.reconcile_scheduled_actions().await
        } else {
            Ok(())
        };
        let queues = self.reconcile_worker_and_workflow_repairs().await;
        let chains = self.reconcile_chain_repairs().await;
        let quotas = if self.gateway.is_some() {
            tokio::select! {
                biased;
                () = self.shutdown.cancelled() => Ok(acteon_state::scan::ScanStats::default()),
                result = self.quota_repair.tick(self.state.as_ref(), self.config.recovery_budget) => result,
            }
        } else {
            Ok(acteon_state::scan::ScanStats::default())
        };
        let history = if let Some(gateway) = &self.gateway {
            self.history_cleanup
                .audit(gateway, self.config.recovery_budget, &self.shutdown)
                .await
        } else {
            Ok(())
        };
        if self.shutdown.is_cancelled() {
            return chains.map_err(Into::into);
        }
        let task_terminal_audits = self.reconcile_task_terminal_audits().await;
        if let Some(gateway) = &self.gateway
            && let Some(removed) = gateway.as_ref().dlq_cleanup_expired().await
            && removed > 0
        {
            debug!(removed, "cleanup: expired DLQ entries removed");
        }

        // Clean up resolved/notified groups that are no longer needed
        let groups = self.group_manager.list_pending_groups();
        debug!(pending_groups = groups.len(), "cleanup: checking groups");

        // Sweep for pending approvals that need notification retry.
        if self.config.enable_approval_retry
            && let Some(tx) = self.approval_retry_tx.clone()
        {
            self.sweep_approval_retries(&tx).await?;
        }

        scheduled?;
        queues?;
        chains?;
        task_terminal_audits?;
        history?;
        let quota_stats = quotas?;
        debug!(
            examined = quota_stats.examined,
            records = quota_stats.records,
            complete = quota_stats.traversal_complete,
            "cleanup: quota discovery repair"
        );
        Ok(())
    }

    /// Bound discovery and channel admission; an unsent row remains discoverable.
    async fn sweep_approval_retries(
        &mut self,
        tx: &mpsc::Sender<ApprovalRetryEvent>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let started = tokio::time::Instant::now();
        let state = &self.state;
        let mut tick = self.approval_retry_scan.tick(self.config.recovery_budget)?;
        let mut retry_count = 0u32;
        let mut capacity_timed_out = false;
        loop {
            // Reserve before consuming the next discovery row. A full channel
            // must neither stall cleanup nor skip the same row every traversal.
            let permit = tokio::select! {
                biased;
                () = self.shutdown.cancelled() => break,
                result = tokio::time::timeout_at(tick.deadline(), tx.reserve()) => match result {
                    Ok(Ok(permit)) => permit,
                    Ok(Err(_)) => { warn!("approval retry event channel closed"); break; }
                    Err(_) => { capacity_timed_out = true; break; }
                },
            };
            let row = tokio::select! {
                biased;
                () = self.shutdown.cancelled() => break,
                result = tick.next(|after, limit| async move {
                    state.scan_keys_by_kind_page_bounded(KeyKind::Approval, after.as_deref(), limit).await
                }) => result?,
            };
            let Some((key, _)) = row else {
                break;
            };
            // Skip claim keys (format: namespace:tenant:approval:id:claim)
            if key.ends_with(":claim") {
                continue;
            }
            let parts: Vec<&str> = key.splitn(4, ':').collect();
            if parts.len() != 4 || parts[2] != KeyKind::Approval.as_str() {
                continue;
            }
            // Buffered page payloads may predate a decision or successful send.
            let record_key = StateKey::new(parts[0], parts[1], KeyKind::Approval, parts[3]);
            let Some(raw_value) = self.state.get(&record_key).await? else {
                continue;
            };
            let value = match &self.payload_encryptor {
                Some(enc) => match enc.decrypt_str(&raw_value) {
                    Ok(value) => value,
                    Err(_) => continue,
                },
                None => raw_value,
            };
            let record: ApprovalRecord = match serde_json::from_str(&value) {
                Ok(r) => r,
                Err(_) => continue,
            };
            // Only retry pending, unsent, non-expired approvals
            if record.status != "pending"
                || record.notification_sent
                || record.expires_at <= self.clock.now()
            {
                continue;
            }
            if record.token != parts[3]
                || record.action.namespace.as_str() != parts[0]
                || record.action.tenant.as_str() != parts[1]
            {
                warn!(%key, "approval retry identity mismatch; retained for repair");
                continue;
            }
            let namespace = parts[0].to_string();
            let tenant = parts[1].to_string();

            let event = ApprovalRetryEvent {
                namespace,
                tenant,
                approval_id: record.token.clone(),
                record,
            };

            permit.send(event);
            retry_count += 1;
        }

        let counts = tick.stats();
        debug!(worker = "approval_retry", count = retry_count, capacity_timed_out, records = counts.records,
            examined = counts.examined, pages = counts.pages, backend_requests = counts.backend_requests,
            exhausted = ?counts.exhausted, elapsed_ms = started.elapsed().as_millis(),
            complete = counts.traversal_complete, cancelled = self.shutdown.is_cancelled(), "approval retry turn");
        Ok(())
    }
}
