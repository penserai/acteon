use acteon_state::{KeyKind, SyncDomain, scan::ScanProgress};

use super::super::BackgroundProcessor;
use crate::GatewayError;

#[derive(Debug, Default)]
pub(crate) struct CacheSyncProgress {
    target_version: Option<i64>,
    scan: ScanProgress,
    rows: Vec<(String, String)>,
}

#[derive(Debug, Default)]
pub(crate) struct TemplateSyncProgress {
    target_version: Option<i64>,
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
        if self.template_sync.target_version.is_none() {
            let version =
                acteon_state::read_sync_version(self.state.as_ref(), SyncDomain::Templates)
                    .await
                    .unwrap_or(0);
            if !gateway
                .sync_versions
                .should_sync(SyncDomain::Templates, version)
            {
                return Ok(());
            }
            self.template_sync.target_version = Some(version);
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
                let version = self.template_sync.target_version.expect("sync version set");
                gateway.install_template_sync_snapshot(
                    std::mem::take(&mut self.template_sync.template_rows),
                    std::mem::take(&mut self.template_sync.profile_rows),
                    version,
                );
                self.template_sync = TemplateSyncProgress::default();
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
            &gateway,
            &mut self.silence_sync,
            SyncDomain::Silences,
            KeyKind::Silence,
            self.config.recovery_budget,
            &self.shutdown,
        )
        .await?;
        if complete {
            let version = self.silence_sync.target_version.expect("sync version set");
            gateway.install_silence_sync_snapshot(
                std::mem::take(&mut self.silence_sync.rows),
                version,
            );
            self.silence_sync = CacheSyncProgress::default();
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
            &gateway,
            &mut self.time_interval_sync,
            SyncDomain::TimeIntervals,
            KeyKind::TimeInterval,
            self.config.recovery_budget,
            &self.shutdown,
        )
        .await?;
        if complete {
            let version = self
                .time_interval_sync
                .target_version
                .expect("sync version set");
            gateway.install_time_interval_sync_snapshot(
                std::mem::take(&mut self.time_interval_sync.rows),
                version,
            );
            self.time_interval_sync = CacheSyncProgress::default();
        }
        Ok(())
    }
}

async fn scan_cache(
    state: &dyn acteon_state::StateStore,
    gateway: &crate::Gateway,
    progress: &mut CacheSyncProgress,
    domain: SyncDomain,
    kind: KeyKind,
    budget: acteon_state::scan::ScanBudget,
    stop: &tokio_util::sync::CancellationToken,
) -> Result<bool, GatewayError> {
    if progress.target_version.is_none() {
        let version = acteon_state::read_sync_version(state, domain)
            .await
            .unwrap_or(0);
        if !gateway.sync_versions.should_sync(domain, version) {
            return Ok(false);
        }
        progress.target_version = Some(version);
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
    log_counts(domain.as_str(), counts, stop.is_cancelled());
    Ok(counts.traversal_complete)
}

fn log_counts(worker: &str, counts: acteon_state::scan::ScanStats, cancelled: bool) {
    tracing::debug!(worker, records = counts.records, examined = counts.examined,
        pages = counts.pages, backend_requests = counts.backend_requests,
        complete = counts.traversal_complete, exhausted = ?counts.exhausted,
        cancelled, "configuration cache sync turn");
}
