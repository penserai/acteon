use tracing::{debug, info, warn};

use acteon_state::{CasResult, KeyKind, StateKey};

use super::super::{BackgroundProcessor, ScheduledActionDueEvent};
use crate::scheduled::{
    DELIVERY_LEASE_SECONDS, DeliveryLease, ScheduledRecord, cleanup_pending, pending_key,
    record_key,
};

impl BackgroundProcessor {
    /// Deliver due records under a durable lease. Discovery remains until the
    /// consumer commits an outcome; channel closure/cancellation cannot lose it.
    pub(crate) async fn process_scheduled_actions(
        &mut self,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let Some(tx) = self.scheduled_action_tx.clone() else {
            return Ok(());
        };
        let started = tokio::time::Instant::now();
        let horizon = *self
            .scheduled_due_horizon
            .get_or_insert_with(|| self.clock.now().timestamp_millis());
        let state = &self.state;
        let mut tick = self.scheduled_due_scan.tick(self.config.recovery_budget)?;
        let mut first_error = None;
        let mut handed_off = 0;
        let mut capacity_timed_out = false;
        loop {
            if tick.stats().traversal_complete
                || tick.stats().records >= self.config.recovery_budget.max_records
            {
                break;
            }
            // Capacity is reserved before discovery and lease admission. A full
            // channel cannot strand a claimed row or skip a hint every traversal.
            let permit = tokio::select! {
                biased;
                () = self.shutdown.cancelled() => break,
                result = tokio::time::timeout_at(tick.deadline(), tx.reserve()) => match result {
                    Ok(Ok(permit)) => permit,
                    Ok(Err(_)) => { warn!("scheduled delivery channel closed; hints remain durable"); break; }
                    Err(_) => { capacity_timed_out = true; break; }
                },
            };
            let row = tokio::select! {
                biased;
                () = self.shutdown.cancelled() => break,
                result = tick.next(|after, limit| async move {
                    state.scan_due_page_bounded(acteon_state::DueIndex::Timeout, horizon, after.as_deref(), limit).await
                }) => result?,
            };
            let Some((key, _)) = row else {
                break;
            };
            let parts: Vec<_> = key.splitn(4, ':').collect();
            if parts.len() != 4 || parts[2] != "pending_scheduled" {
                continue;
            }
            match Self::claim_scheduled_action(
                state.as_ref(),
                self.clock.as_ref(),
                self.payload_encryptor.as_deref(),
                parts[0],
                parts[1],
                parts[3],
            )
            .await
            {
                Ok(Some(event)) => {
                    info!(action_id = %event.action_id, "handing off scheduled delivery");
                    permit.send(event);
                    handed_off += 1;
                }
                Ok(None) => {}
                Err(error) => {
                    warn!(%error, %key, "scheduled claim failed; other hints continue");
                    first_error.get_or_insert(error);
                }
            }
        }
        let counts = tick.stats();
        if counts.traversal_complete {
            self.scheduled_due_horizon = None;
        }
        debug!(worker = "scheduled_due", horizon, records = counts.records, examined = counts.examined,
            pages = counts.pages, backend_requests = counts.backend_requests, complete = counts.traversal_complete,
            exhausted = ?counts.exhausted, capacity_timed_out, handed_off,
            cancelled = self.shutdown.is_cancelled(), elapsed_ms = started.elapsed().as_millis(),
            "scheduled due-index turn");
        first_error.map_or(Ok(()), Err)
    }

    async fn claim_scheduled_action(
        state: &dyn acteon_state::StateStore,
        clock: &dyn acteon_time::Clock,
        encryptor: Option<&acteon_crypto::PayloadEncryptor>,
        namespace: &str,
        tenant: &str,
        id: &str,
    ) -> Result<Option<ScheduledActionDueEvent>, Box<dyn std::error::Error + Send + Sync>> {
        // Honor outstanding claims written by the preceding worker version.
        let legacy_claim = StateKey::new(
            namespace,
            tenant,
            KeyKind::ScheduledAction,
            format!("{id}:claim"),
        );
        if state.get(&legacy_claim).await?.is_some() {
            return Ok(None);
        }
        let key = record_key(namespace, tenant, id);
        for _ in 0..5 {
            let Some((raw, version)) = state.get_versioned(&key).await? else {
                cleanup_pending(state, namespace, tenant, id).await?;
                return Ok(None);
            };
            let clear = match encryptor.map_or_else(|| Ok(raw.clone()), |enc| enc.decrypt_str(&raw))
            {
                Ok(clear) => clear,
                Err(error) => {
                    warn!(%error, action_id = id, "unreadable scheduled record; retained for repair");
                    return Ok(None);
                }
            };
            let mut record: ScheduledRecord = match serde_json::from_str(&clear) {
                Ok(record) => record,
                Err(error) => {
                    warn!(%error, action_id = id, "invalid scheduled record; retained for repair");
                    return Ok(None);
                }
            };
            if let Err(error) = record.validate_scope(namespace, tenant, id) {
                warn!(%error, action_id = id, "invalid scheduled scope; retained for repair");
                return Ok(None);
            }
            if record.completed_at.is_some() {
                cleanup_pending(state, namespace, tenant, id).await?;
                return Ok(None);
            }
            let now = clock.now();
            if record.scheduled_for > now {
                state
                    .index_timeout(
                        &pending_key(namespace, tenant, id),
                        record.scheduled_for.timestamp_millis(),
                    )
                    .await?;
                return Ok(None);
            }
            if record
                .delivery
                .as_ref()
                .is_some_and(|lease| lease.expires_at > now)
            {
                return Ok(None);
            }
            let token = uuid::Uuid::new_v4().to_string();
            record.delivery = Some(DeliveryLease {
                token: token.clone(),
                expires_at: now + chrono::Duration::seconds(i64::from(DELIVERY_LEASE_SECONDS)),
                started: false,
            });
            let raw = serde_json::to_string(&record)?;
            let encrypted = match encryptor {
                Some(enc) => enc.encrypt_str(&raw)?,
                None => raw,
            };
            if state
                .compare_and_swap(&key, version, &encrypted, None)
                .await?
                == CasResult::Ok
            {
                return Ok(Some(ScheduledActionDueEvent {
                    namespace: namespace.to_owned(),
                    tenant: tenant.to_owned(),
                    action_id: id.to_owned(),
                    delivery_token: token,
                    action: record.action,
                }));
            }
        }
        debug!(
            action_id = id,
            "scheduled delivery claim contention; retry next tick"
        );
        Ok(None)
    }

    /// Rebuild missing discovery entries from authoritative records, including
    /// interrupted initial writes and handoffs made by the previous worker.
    /// Runs on the cleanup cadence rather than on every due poll.
    pub(crate) async fn reconcile_scheduled_actions(
        &mut self,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let started = tokio::time::Instant::now();
        let state = &self.state;
        let mut tick = self
            .scheduled_repair_scan
            .tick(self.config.recovery_budget)?;
        let mut first_error = None;
        let mut repaired = 0;
        loop {
            let row = tokio::select! {
                biased;
                () = self.shutdown.cancelled() => break,
                result = tick.next(|after, limit| async move {
                    state.scan_keys_by_kind_page_bounded(KeyKind::ScheduledAction, after.as_deref(), limit).await
                }) => result?,
            };
            let Some((key, _)) = row else {
                break;
            };
            match crate::scheduled::repair_discovery(
                state.as_ref(),
                self.payload_encryptor.as_deref(),
                &key,
            )
            .await
            {
                Ok(done) => repaired += usize::from(done),
                Err(error) => {
                    warn!(%error, %key, "scheduled discovery repair failed; other records continue");
                    first_error.get_or_insert(error);
                }
            }
        }
        let counts = tick.stats();
        debug!(worker = "scheduled_repair", repaired, records = counts.records,
            examined = counts.examined, pages = counts.pages, backend_requests = counts.backend_requests,
            exhausted = ?counts.exhausted, complete = counts.traversal_complete,
            elapsed_ms = started.elapsed().as_millis(), cancelled = self.shutdown.is_cancelled(), "scheduled discovery repair turn");
        if let Some(error) = first_error {
            return Err(error.into());
        }
        Ok(())
    }
}
