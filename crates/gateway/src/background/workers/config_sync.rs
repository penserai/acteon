use acteon_state::{KeyKind, scan::ScanProgress};

use super::super::BackgroundProcessor;
use crate::GatewayError;

#[derive(Debug, Default)]
pub(crate) struct CacheSyncProgress {
    ticket: Option<crate::sync_state::SyncTicket>,
    scan: ScanProgress,
    rows: Vec<(String, String)>,
}

#[derive(Debug, Default)]
pub(crate) struct TemplateSyncProgress {
    ticket: Option<crate::sync_state::SyncTicket>,
    templates: ScanProgress,
    profiles: ScanProgress,
    template_rows: Vec<(String, String)>,
    profile_rows: Vec<(String, String)>,
    profiles_phase: bool,
}

impl BackgroundProcessor {
    pub(crate) async fn sync_templates_from_store_bounded(&mut self) -> Result<(), GatewayError> {
        let Some(gateway) = self.gateway.clone() else {
            return Ok(());
        };
        if self.template_sync.ticket.is_none() {
            self.template_sync.ticket = gateway
                .configuration
                .templates
                .begin_sync(self.state.as_ref(), false)
                .await?;
            if self.template_sync.ticket.is_none() {
                return Ok(());
            }
        }
        let kind = if self.template_sync.profiles_phase {
            KeyKind::TemplateProfile
        } else {
            KeyKind::Template
        };
        let progress = if self.template_sync.profiles_phase {
            &mut self.template_sync.profiles
        } else {
            &mut self.template_sync.templates
        };
        let state = &self.state;
        let mut tick = progress.tick(self.config.recovery_budget)?;
        loop {
            let row = tokio::select! {
                biased;
                () = self.shutdown.cancelled() => break,
                result = tick.next(|after, limit| {
                    let kind = kind.clone();
                    async move { state.scan_keys_by_kind_page_bounded(kind, after.as_deref(), limit).await }
                }) => result?,
            };
            let Some(row) = row else { break };
            if self.template_sync.profiles_phase {
                self.template_sync.profile_rows.push(row);
            } else {
                self.template_sync.template_rows.push(row);
            }
        }
        let counts = tick.stats();
        if counts.traversal_complete {
            if self.template_sync.profiles_phase {
                let completed = std::mem::take(&mut self.template_sync);
                gateway
                    .install_template_sync_snapshot(
                        completed.template_rows,
                        completed.profile_rows,
                        completed.ticket.expect("sync ticket set"),
                    )
                    .await?;
            } else {
                self.template_sync.profiles_phase = true;
            }
        }
        log_counts("template_sync", counts, self.shutdown.is_cancelled());
        Ok(())
    }

    pub(crate) async fn sync_silences_from_store_bounded(&mut self) -> Result<(), GatewayError> {
        let Some(gateway) = self.gateway.clone() else {
            return Ok(());
        };
        let complete = scan_cache(
            self.state.as_ref(),
            &gateway.configuration.silences,
            &mut self.silence_sync,
            KeyKind::Silence,
            self.config.recovery_budget,
            &self.shutdown,
        )
        .await?;
        if complete {
            let completed = std::mem::take(&mut self.silence_sync);
            gateway
                .install_silence_sync_snapshot(
                    completed.rows,
                    completed.ticket.expect("sync ticket set"),
                )
                .await?;
        }

        Ok(())
    }

    pub(crate) async fn sync_time_intervals_from_store_bounded(
        &mut self,
    ) -> Result<(), GatewayError> {
        let Some(gateway) = self.gateway.clone() else {
            return Ok(());
        };
        let complete = scan_cache(
            self.state.as_ref(),
            &gateway.configuration.time_intervals,
            &mut self.time_interval_sync,
            KeyKind::TimeInterval,
            self.config.recovery_budget,
            &self.shutdown,
        )
        .await?;
        if complete {
            let completed = std::mem::take(&mut self.time_interval_sync);
            gateway
                .install_time_interval_sync_snapshot(
                    completed.rows,
                    completed.ticket.expect("sync ticket set"),
                )
                .await?;
        }

        Ok(())
    }
}

async fn scan_cache<T: crate::sync_state::ConfigurationValue + Send + Sync>(
    state: &dyn acteon_state::StateStore,
    cache: &crate::sync_state::Revisioned<T>,
    progress: &mut CacheSyncProgress,
    kind: KeyKind,
    budget: acteon_state::scan::ScanBudget,
    stop: &tokio_util::sync::CancellationToken,
) -> Result<bool, GatewayError> {
    if progress.ticket.is_none() {
        progress.ticket = cache.begin_sync(state, false).await?;
        if progress.ticket.is_none() {
            return Ok(false);
        }
    }
    let mut tick = progress.scan.tick(budget)?;
    loop {
        let row = tokio::select! {
            biased;
            () = stop.cancelled() => break,
            result = tick.next(|after, limit| {
                let kind = kind.clone();
                async move { state.scan_keys_by_kind_page_bounded(kind, after.as_deref(), limit).await }
            }) => result?,
        };
        let Some(row) = row else { break };
        progress.rows.push(row);
    }
    let counts = tick.stats();
    log_counts("configuration_sync", counts, stop.is_cancelled());
    Ok(counts.traversal_complete)
}

fn log_counts(worker: &str, counts: acteon_state::scan::ScanStats, cancelled: bool) {
    tracing::debug!(worker, records = counts.records, examined = counts.examined,
        pages = counts.pages, backend_requests = counts.backend_requests,
        complete = counts.traversal_complete, exhausted = ?counts.exhausted,
        cancelled, "configuration cache sync turn");
}
