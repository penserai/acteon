//! Recovery reads immutable acceptance; all new effects still register at the
//! governed executor's authority/budget CAS. A task projection is never a queue.
use super::ExecutionAuthorityRuntime;
use crate::config::AgentServiceDriverConfig;
use acteon_executor::governed::GovernedProviderStatus;
use acteon_gateway::agent_runtime::{
    ACCEPTANCE_KIND, AgentProviderRuntime, accepted_agent_binding_digest_with_encryptor,
    accepted_agent_requires_federation_authentication_with_encryptor,
};
use acteon_state::{
    KeyKind,
    scan::{ScanBudget, ScanProgress},
};
use futures::FutureExt;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::Arc,
    time::Duration,
};
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

type WorkId = (String, String, Uuid);
type Work = (Arc<AgentProviderRuntime>, WorkId);
type ScopeId = (String, String);
#[derive(Default)]
struct DriverScanState {
    cursors: BTreeMap<ScopeId, ScanProgress>,
    last_scope: Option<ScopeId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AcceptanceScanMode {
    Hints,
    Audit,
}

#[derive(Default)]
struct DriverDiscovery {
    hints: DriverScanState,
    audit: DriverScanState,
    next_audit: Option<tokio::time::Instant>,
    audited_last: bool,
}

impl DriverDiscovery {
    fn turn(
        &mut self,
        now: tokio::time::Instant,
        audit_interval: Duration,
    ) -> (AcceptanceScanMode, &mut DriverScanState) {
        let due = *self.next_audit.get_or_insert(now + audit_interval);
        // Audit gets a whole bounded turn, including with a one-page budget.
        // Always leave a hint turn between audits, even after a slow audit.
        if now >= due && !self.audited_last {
            self.next_audit = Some(now + audit_interval);
            self.audited_last = true;
            (AcceptanceScanMode::Audit, &mut self.audit)
        } else {
            self.audited_last = false;
            (AcceptanceScanMode::Hints, &mut self.hints)
        }
    }
}

pub struct AgentServiceDriver {
    stop: CancellationToken,
    task: JoinHandle<()>,
}
impl AgentServiceDriver {
    /// Stop admission immediately, before other server components drain.
    pub fn begin_shutdown(&self) {
        self.stop.cancel();
    }

    /// Stop taking work, allow bounded completion, then retain any ambiguous
    /// started work as unresolved. Aborting a future is never a cancellation ACK.
    pub async fn shutdown(mut self, timeout: Duration) {
        self.begin_shutdown();
        if tokio::time::timeout(timeout, &mut self.task).await.is_err() {
            self.task.abort();
            let _ = self.task.await;
        }
    }
}
impl ExecutionAuthorityRuntime {
    pub fn spawn_agent_driver(
        self: &Arc<Self>,
        config: &AgentServiceDriverConfig,
    ) -> Result<Option<AgentServiceDriver>, String> {
        config.validate()?;
        if !config.enabled
            || self
                .scopes
                .values()
                .all(|scope| scope.agent_bindings.is_empty())
        {
            return Ok(None);
        }
        let stop = CancellationToken::new();
        let runtime = self.clone();
        let config = config.clone();
        let cancellation = stop.clone();
        let task = tokio::spawn(async move {
            runtime.run_agent_driver(config, cancellation).await;
        });
        Ok(Some(AgentServiceDriver { stop, task }))
    }
    async fn run_agent_driver(
        self: Arc<Self>,
        config: AgentServiceDriverConfig,
        stop: CancellationToken,
    ) {
        let mut ticks = tokio::time::interval(Duration::from_millis(config.poll_interval_ms));
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut discovery = DriverDiscovery::default();
        let mut active = BTreeSet::new();
        let mut jobs = JoinSet::new();
        let mut job_ids = HashMap::new();
        loop {
            tokio::select! {
                () = stop.cancelled() => break,
                completion = jobs.join_next_with_id(), if !jobs.is_empty() => {
                    match completion {
                        Some(Ok((task_id, id))) => { job_ids.remove(&task_id); active.remove(&id); },
                        Some(Err(error)) => {
                            if let Some(id) = job_ids.remove(&error.id()) { active.remove(&id); }
                            tracing::warn!("agent driver task failed; durable evidence retained");
                        },
                        None => {},
                    }
                },
                _ = ticks.tick() => {
                    let available = config.max_parallel.saturating_sub(jobs.len());
                    if available == 0 { continue; }
                    let (mode, scan) = discovery.turn(tokio::time::Instant::now(), Duration::from_millis(config.scan_audit_interval_ms));
                    if let Ok(work) = self.agent_work(scan, mode, &active, available, &config, &stop).await {
                        for (runtime, id) in work {
                            if stop.is_cancelled() { break; }
                            active.insert(id.clone());
                            let scheduled = id.clone();
                            let handle = jobs.spawn(async move {
                                let result = std::panic::AssertUnwindSafe(runtime.resume(id.2)).catch_unwind().await;
                                if !matches!(result, Ok(Ok(_))) {
                                    tracing::debug!(task_id=%id.2, "agent start or recovery refused; evidence retained");
                                }
                                id
                            });
                            job_ids.insert(handle.id(), scheduled);
                        }
                    } else {
                        tracing::warn!("agent acceptance scan unavailable; no work started");
                    }
                },
            }
        }
        while jobs.join_next().await.is_some() {}
    }

    async fn agent_work(
        &self,
        scan: &mut DriverScanState,
        mode: AcceptanceScanMode,
        active: &BTreeSet<WorkId>,
        limit: usize,
        config: &AgentServiceDriverConfig,
        stop: &CancellationToken,
    ) -> Result<Vec<Work>, String> {
        let mut out = Vec::new();
        let deadline =
            tokio::time::Instant::now() + Duration::from_millis(config.scan_time_budget_ms);
        let mut remaining = config.scan_batch_size;
        let mut remaining_pages = config.scan_max_pages;
        let scopes = rotating_scopes(
            &self.scopes,
            scan.last_scope.as_ref(),
            config.scan_max_pages,
        );
        for (identity, scope) in scopes {
            if remaining == 0
                || remaining_pages == 0
                || stop.is_cancelled()
                || tokio::time::Instant::now() >= deadline
            {
                break;
            }
            scan.last_scope = Some(identity.clone());
            if scope.agent_bindings.is_empty() {
                continue;
            }
            let progress = scan.cursors.entry(identity.clone()).or_default();
            let mut tick = progress
                .tick(ScanBudget {
                    max_records: remaining,
                    max_pages: remaining_pages,
                    page_size: remaining.min(1_000),
                    max_duration: deadline
                        .saturating_duration_since(tokio::time::Instant::now())
                        .max(Duration::from_nanos(1)),
                })
                .map_err(|error| error.to_string())?;
            let bindings: BTreeMap<_, _> = scope
                .agent_bindings
                .values()
                .map(|runtime| (runtime.binding_digest(), runtime))
                .collect();
            loop {
                let entry = tokio::select! {
                    biased;
                    () = stop.cancelled() => break,
                    result = tick.next(|after, limit| async move {
                        match mode {
                            AcceptanceScanMode::Hints => self.state.scan_hint_keys_page(
                                &identity.0, &identity.1,
                                KeyKind::Custom(ACCEPTANCE_KIND.into()), after.as_deref(), limit,
                            ).await,
                            AcceptanceScanMode::Audit => self.state.scan_keys_page_bounded(
                                &identity.0, &identity.1,
                                KeyKind::Custom(ACCEPTANCE_KIND.into()), None, after.as_deref(), limit,
                            ).await,
                        }
                    }) => match result {
                        Ok(row) => row,
                        Err(error) => {
                            tracing::warn!(%error, namespace = %identity.0, tenant = %identity.1,
                                "agent acceptance page unavailable; retaining cursor");
                            break;
                        },
                    },
                };
                let Some((key, raw)) = entry else {
                    break;
                };
                let work = tokio::select! {
                    biased;
                    () = stop.cancelled() => break,
                    result = tokio::time::timeout_at(
                        deadline,
                        self.select_agent_work(identity, &bindings, active, &key, &raw),
                    ) => match result {
                        Ok(Some(work)) => work,
                        Ok(None) => continue,
                        Err(_) => break,
                    },
                };
                out.push(work);
                if out.len() == limit {
                    break;
                }
            }
            let stats = tick.stats();
            tracing::debug!(
                worker = "agent_acceptance", ?mode, namespace = %identity.0, tenant = %identity.1,
                records = stats.records, examined = stats.examined, pages = stats.pages,
                backend_requests = stats.backend_requests, migration_pages = stats.migration_pages,
                complete = stats.traversal_complete, exhausted = ?stats.exhausted,
                "agent recovery scan turn",
            );
            remaining = remaining.saturating_sub(stats.records.max(stats.examined));
            remaining_pages = remaining_pages.saturating_sub(stats.pages);
            if out.len() == limit {
                break;
            }
        }
        Ok(out)
    }
    // Discovery never authorizes execution. Observe current durable authority before
    // scheduling; resume checks it again at the existing executor admission boundary.
    async fn select_agent_work(
        &self,
        identity: &ScopeId,
        bindings: &BTreeMap<&str, &Arc<AgentProviderRuntime>>,
        active: &BTreeSet<WorkId>,
        key: &str,
        raw: &str,
    ) -> Option<Work> {
        let encryptor = self.encryptor.as_deref();
        if !background_resume_candidate(raw, encryptor) {
            return None;
        }
        let digest = accepted_agent_binding_digest_with_encryptor(raw, encryptor).ok()?;
        let runtime = bindings.get(digest.as_str())?;
        let id = runtime.acceptance_task_id(raw).ok()?;
        let expected = acteon_state::StateKey::new(
            identity.0.as_str(),
            identity.1.as_str(),
            KeyKind::Custom(ACCEPTANCE_KIND.into()),
            id.to_string(),
        )
        .canonical();
        let work_id = (identity.0.clone(), identity.1.clone(), id);
        if key != expected || active.contains(&work_id) {
            return None;
        }
        let observation = runtime.observe(id).await.ok()?;
        if observation.future_starts_blocked {
            return None;
        }
        if observation.execution.as_ref().is_some_and(|receipt| {
            matches!(
                receipt.status,
                GovernedProviderStatus::Completed { .. }
                    | GovernedProviderStatus::InFlight { .. }
                    | GovernedProviderStatus::ReconciliationRequired { .. }
            )
        }) {
            return None;
        }
        if !(matches!(
            observation.task.status.state,
            acteon_core::TaskState::Submitted | acteon_core::TaskState::Working
        ) || (observation.continuation_pending
            && observation.task.status.state == acteon_core::TaskState::InputRequired))
        {
            return None;
        }
        Some(((*runtime).clone(), work_id))
    }
}

// Only route a bounded hint. The fixed runtime checks the complete acceptance,
// signature, lineage and original binding again. Federated work requires a peer.
fn background_resume_candidate(
    raw: &str,
    encryptor: Option<&acteon_crypto::PayloadEncryptor>,
) -> bool {
    !accepted_agent_requires_federation_authentication_with_encryptor(raw, encryptor)
        .unwrap_or(true)
}

// Seek directly to the next configured scope; never allocate the entire scope
// population. The next tick starts after the last attempted scope, even if it
// failed or contains enough retained history to consume the entire record budget.
fn rotating_scopes<'a, T>(
    scopes: &'a BTreeMap<ScopeId, T>,
    after: Option<&ScopeId>,
    limit: usize,
) -> Vec<(&'a ScopeId, &'a T)> {
    use std::ops::Bound::{Excluded, Unbounded};
    match after {
        Some(after) => scopes
            .range::<ScopeId, _>((Excluded(after), Unbounded))
            .chain(scopes.range::<ScopeId, _>(..=after))
            .take(limit)
            .collect(),
        None => scopes.iter().take(limit).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_driver_configuration_defaults_to_a_bounded_audit_cadence() {
        let mut config: AgentServiceDriverConfig = serde_json::from_value(serde_json::json!({
            "enabled": true, "poll_interval_ms": 100, "max_parallel": 2, "scan_batch_size": 4,
        }))
        .unwrap();
        assert_eq!(config.scan_audit_interval_ms, 5_000);
        config.validate().unwrap();
        config.scan_audit_interval_ms = 0;
        assert!(config.validate().is_err());
    }

    #[test]
    fn hints_and_canonical_audits_keep_independent_fair_progress() {
        let mut discovery = DriverDiscovery::default();
        let start = tokio::time::Instant::now();
        let period = Duration::from_secs(5);
        let hint_scope = ("ns".into(), "hint-tenant".into());
        let audit_scope = ("ns".into(), "audit-tenant".into());
        let (mode, progress) = discovery.turn(start, period);
        assert_eq!(mode, AcceptanceScanMode::Hints);
        progress.last_scope = Some(hint_scope.clone());
        let (mode, progress) = discovery.turn(start + period, period);
        assert_eq!(mode, AcceptanceScanMode::Audit);
        assert!(progress.last_scope.is_none());
        progress.last_scope = Some(audit_scope.clone());
        // Even an audit longer than its cadence must leave a normal hint turn.
        let late = start + period * 10;
        let (mode, progress) = discovery.turn(late, period);
        assert_eq!(mode, AcceptanceScanMode::Hints);
        assert_eq!(progress.last_scope.as_ref(), Some(&hint_scope));
        let (mode, progress) = discovery.turn(late, period);
        assert_eq!(mode, AcceptanceScanMode::Audit);
        assert_eq!(progress.last_scope.as_ref(), Some(&audit_scope));
        assert_eq!(discovery.turn(late, period).0, AcceptanceScanMode::Hints);
    }

    #[test]
    fn scope_rotation_bounds_work_and_reaches_small_tenants() {
        let scopes: BTreeMap<_, _> = (0..100)
            .map(|i| (("ns".into(), format!("tenant-{i:03}")), ()))
            .collect();
        let mut last = None;
        let mut visited = BTreeSet::new();
        for _ in 0..100 {
            let turn = rotating_scopes(&scopes, last.as_ref(), 4);
            assert_eq!(turn.len(), 4);
            // Model the first tenant consuming the entire admission budget.
            let identity = turn[0].0.clone();
            visited.insert(identity.clone());
            last = Some(identity);
        }
        assert_eq!(visited.len(), 100);
        assert_eq!(
            rotating_scopes(&scopes, last.as_ref(), 4)[0].0,
            scopes.first_key_value().unwrap().0
        );
    }
}
