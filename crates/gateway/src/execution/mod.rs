//! Durable-execution support: per-execution event history, external
//! signals, search attributes, and cross-chain visibility queries.
//!
//! The history log lives in the state store under
//! `KeyKind::Custom("exec_history")` keyed by execution ID and is shared by
//! task chains and workflow executions, so `GET /v1/executions/{id}/history`
//! works uniformly for both.

#![allow(clippy::wildcard_imports)]

mod handoff;
mod history;
pub(crate) mod recovery;
pub(crate) mod retention;
mod sequence;
mod signals;

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::time::Duration;

use chrono::{DateTime, Utc};
use tracing::{debug, warn};

use acteon_core::chain::WaitState;
use acteon_core::{
    Action, ActionOutcome, ChainState, ChainStatus, ExecutionEventType, ExecutionHistory,
};
use acteon_state::scan::{ScanBudget, ScanProgress};
use acteon_state::{KeyKind, StateKey};

use crate::error::GatewayError;
use crate::gateway::Gateway;

/// State-store kind for execution history event entries.
pub(crate) const EXEC_HISTORY_KIND: &str = "exec_history";
/// State-store kind for the per-execution history sequence counter.
pub(crate) const EXEC_HISTORY_SEQ_KIND: &str = "exec_history_seq";
/// State-store kind for terminal history receipts. Each receipt records the
/// event and its allocated sequence until the append is acknowledged.
pub(crate) const EXEC_HISTORY_TERMINAL_KIND: &str = "exec_history_terminal";
/// State-store kind for buffered chain signals.
pub(crate) const CHAIN_SIGNAL_KIND: &str = "chain_signal";
/// State-store kind for pinned (immutable) chain definitions, keyed
/// `{name}@{version}` within a namespace/tenant. Written once when the
/// first execution pins a version; every execution of that version
/// resolves it from here instead of embedding a snapshot per execution.
pub(crate) const PINNED_CHAIN_DEF_KIND: &str = "chain_def_pinned";
/// Newest-first durable discovery for execution visibility queries.
pub(crate) const EXECUTION_LISTING_KIND: &str = "execution_listing";
pub(crate) const CHAIN_CHILD_KIND: &str = "chain_child";
pub(crate) const CHAIN_CHILD_ADMISSION_KIND: &str = "chain_child_admission";

/// Size cap for the process-local pinned-definition cache; reaching it
/// clears the cache (entries are immutable and re-loadable, so eviction
/// correctness is trivial).
const PINNED_CONFIG_CACHE_CAP: usize = 256;

/// How long a buffered (not-yet-consumed) signal is retained.
const SIGNAL_BUFFER_TTL: Duration = Duration::from_hours(168);
const CANCELLATION_HANDOFF_LEASE_SECONDS: i64 = 60;
const MAX_CANCELLATION_HANDOFF_CAS_ATTEMPTS: usize = 5;

#[derive(Debug, Default)]
pub(crate) struct PinnedDefinitionGcProgress {
    chain_scan: ScanProgress,
    pin_scan: ScanProgress,
    referenced: HashSet<(String, String, String, u64)>,
    current_versions: HashMap<String, u64>,
    phase: PinnedDefinitionGcPhase,
}

#[derive(Debug, Default, PartialEq, Eq)]
enum PinnedDefinitionGcPhase {
    #[default]
    References,
    Pins,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct HistoryEventReceipt {
    event: acteon_core::ExecutionEvent,
}

fn signal_buffer_key(namespace: &str, tenant: &str, chain_id: &str, signal_name: &str) -> StateKey {
    StateKey::new(
        namespace,
        tenant,
        KeyKind::Custom(CHAIN_SIGNAL_KIND.into()),
        format!("{chain_id}:{signal_name}"),
    )
}

/// Filters for listing executions across chains.
#[derive(Debug, Default, Clone)]
pub struct ExecutionFilter {
    /// Only executions of this chain definition.
    pub chain_name: Option<String>,
    /// Only executions in this status.
    pub status: Option<ChainStatus>,
    /// Only executions started at or after this time.
    pub started_after: Option<DateTime<Utc>>,
    /// Only executions started at or before this time.
    pub started_before: Option<DateTime<Utc>>,
    /// Only executions whose search attributes contain all of these
    /// key/value pairs (string comparison).
    pub attributes: Vec<(String, String)>,
    /// Maximum number of executions to return (default 200).
    pub limit: Option<usize>,
    /// Opaque continuation returned by the preceding page.
    pub cursor: Option<String>,
}

/// One bounded, newest-first execution query page.
#[derive(Debug, Clone)]
pub struct ExecutionPage {
    pub executions: Vec<ChainState>,
    pub next_cursor: Option<String>,
    pub examined: usize,
}

/// One bounded execution-history page in ascending sequence order.
#[derive(Debug, Clone)]
pub struct ExecutionHistoryPage {
    pub history: ExecutionHistory,
    pub next_cursor: Option<String>,
    pub examined: usize,
}

const MAX_EXECUTION_QUERY_LIMIT: usize = 200;
const MAX_EXECUTION_QUERY_EXAMINED: usize = 1_000;

impl Gateway {
    pub(super) fn execution_listing_key(chain: &ChainState) -> StateKey {
        let rank =
            u64::try_from(i128::from(i64::MAX) - i128::from(chain.started_at.timestamp_millis()))
                .expect("the full signed timestamp range maps into u64");
        StateKey::new(
            chain.namespace.as_str(),
            chain.tenant.as_str(),
            KeyKind::Custom(EXECUTION_LISTING_KIND.into()),
            format!("{rank:020}:{}", chain.chain_id),
        )
    }

    /// Rebuild the query projection from canonical state. This carries no
    /// execution authority and is safe for canonical recovery to repeat.
    pub(crate) async fn repair_execution_listing_index(
        &self,
        chain: &ChainState,
    ) -> Result<(), GatewayError> {
        let ttl = chain
            .history_retention
            .as_ref()
            .filter(|marker| marker.applied)
            .map(|marker| retention::remaining(marker, self.clock.now()));
        self.state
            .set(
                &Self::execution_listing_key(chain),
                chain.chain_id.as_str(),
                ttl,
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn repair_chain_child_index(
        &self,
        chain: &ChainState,
    ) -> Result<(), GatewayError> {
        let Some(parent_id) = chain.parent_chain_id.as_deref() else {
            return Ok(());
        };
        let key = StateKey::new(
            chain.namespace.as_str(),
            chain.tenant.as_str(),
            KeyKind::Custom(CHAIN_CHILD_KIND.into()),
            format!("{parent_id}:{}", chain.chain_id),
        );
        if chain.status.is_active() {
            self.state.set(&key, chain.chain_id.as_str(), None).await?;
        } else {
            self.state.delete(&key).await?;
        }
        Ok(())
    }

    pub(crate) async fn indexed_child_chain_ids(
        &self,
        namespace: &str,
        tenant: &str,
        parent_id: &str,
    ) -> Result<Vec<String>, GatewayError> {
        let prefix = format!("{parent_id}:");
        let mut children = Vec::new();
        let mut cursor: Option<String> = None;
        let mut data_pages = 0usize;
        let mut migration_hops = 0usize;
        while data_pages < 10 && migration_hops < 256 {
            let page = self
                .state
                .scan_keys_page_bounded(
                    namespace,
                    tenant,
                    KeyKind::Custom(CHAIN_CHILD_KIND.into()),
                    Some(&prefix),
                    cursor.as_deref(),
                    100,
                )
                .await?;
            if page.entries.is_empty() && page.index_migration {
                migration_hops += 1;
            } else {
                data_pages += 1;
                children.extend(page.entries.into_iter().map(|(_, child_id)| child_id));
            }
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        Ok(children)
    }

    /// Advance periodic pinned-definition collection by one bounded scheduling
    /// turn. Reference discovery and pin deletion are separate resumable
    /// traversals, so neither backend population is materialized in memory.
    /// The explicit maintenance API below remains a complete sweep.
    pub(crate) async fn gc_pinned_definitions_bounded(
        &self,
        progress: &mut PinnedDefinitionGcProgress,
        budget: ScanBudget,
        stop: &tokio_util::sync::CancellationToken,
    ) -> Result<usize, GatewayError> {
        if progress.current_versions.is_empty()
            && progress.referenced.is_empty()
            && progress.phase == PinnedDefinitionGcPhase::References
        {
            progress.current_versions = self.chain_domain.current_versions();
        }

        if progress.phase == PinnedDefinitionGcPhase::References {
            self.gc_scan_pinned_references(progress, budget, stop)
                .await?;
            return Ok(0);
        }

        self.gc_sweep_unreferenced_pins(progress, budget, stop)
            .await
    }

    async fn gc_scan_pinned_references(
        &self,
        progress: &mut PinnedDefinitionGcProgress,
        budget: ScanBudget,
        stop: &tokio_util::sync::CancellationToken,
    ) -> Result<(), GatewayError> {
        let mut tick = progress.chain_scan.tick(budget)?;
        let mut abort = None;
        loop {
            let entry = tokio::select! {
                biased;
                () = stop.cancelled() => break,
                result = tick.next(|after, limit| async move {
                    self.state
                        .scan_keys_by_kind_page_bounded(
                            KeyKind::Chain,
                            after.as_deref(),
                            limit,
                        )
                        .await
                }) => result?,
            };
            let Some((key, raw)) = entry else { break };
            let parts: Vec<&str> = key.splitn(4, ':').collect();
            if parts.len() < 4 {
                continue;
            }
            let json = match self.decrypt_state_value(&raw) {
                Ok(json) => json,
                Err(error) => {
                    abort = Some(GatewayError::ChainError(format!(
                        "pinned-definition GC aborted: failed to decrypt chain state {key}: {error}"
                    )));
                    break;
                }
            };
            let value: serde_json::Value = match serde_json::from_str(&json) {
                Ok(value) => value,
                Err(error) => {
                    abort = Some(GatewayError::ChainError(format!(
                        "pinned-definition GC aborted: failed to parse chain state {key}: {error}"
                    )));
                    break;
                }
            };
            let Some(name) = value.get("chain_name").and_then(|value| value.as_str()) else {
                continue;
            };
            let version = value
                .get("chain_version")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(1);
            progress.referenced.insert((
                parts[0].to_owned(),
                parts[1].to_owned(),
                name.to_owned(),
                version,
            ));
        }
        let complete = tick.stats().traversal_complete;
        if let Some(error) = abort {
            *progress = PinnedDefinitionGcProgress::default();
            return Err(error);
        }
        if complete {
            progress.phase = PinnedDefinitionGcPhase::Pins;
        }
        Ok(())
    }

    async fn gc_sweep_unreferenced_pins(
        &self,
        progress: &mut PinnedDefinitionGcProgress,
        budget: ScanBudget,
        stop: &tokio_util::sync::CancellationToken,
    ) -> Result<usize, GatewayError> {
        let mut deleted = 0usize;
        let mut tick = progress.pin_scan.tick(budget)?;
        loop {
            let entry = tokio::select! {
                biased;
                () = stop.cancelled() => break,
                result = tick.next(|after, limit| async move {
                    self.state
                        .scan_keys_by_kind_page_bounded(
                            KeyKind::Custom(PINNED_CHAIN_DEF_KIND.into()),
                            after.as_deref(),
                            limit,
                        )
                        .await
                }) => result?,
            };
            let Some((key, _)) = entry else { break };
            let parts: Vec<&str> = key.splitn(4, ':').collect();
            if parts.len() < 4 {
                continue;
            }
            let (namespace, tenant, id) = (parts[0], parts[1], parts[3]);
            let Some((name, version)) = id.rsplit_once('@') else {
                continue;
            };
            let Ok(version) = version.parse::<u64>() else {
                continue;
            };
            if progress
                .current_versions
                .get(name)
                .is_some_and(|current| version.saturating_add(1) >= *current)
                || progress.referenced.contains(&(
                    namespace.to_owned(),
                    tenant.to_owned(),
                    name.to_owned(),
                    version,
                ))
            {
                continue;
            }
            let state_key = StateKey::new(
                namespace,
                tenant,
                KeyKind::Custom(PINNED_CHAIN_DEF_KIND.into()),
                id,
            );
            match self.state.delete(&state_key).await {
                Ok(_) => {
                    deleted += 1;
                    self.chain_domain.remove_pinned(&(
                        namespace.to_owned(),
                        tenant.to_owned(),
                        name.to_owned(),
                        version,
                    ));
                }
                Err(error) => {
                    warn!(%key, %error, "failed to delete unreferenced pinned definition");
                }
            }
        }
        if tick.stats().traversal_complete {
            *progress = PinnedDefinitionGcProgress::default();
        }
        Ok(deleted)
    }

    pub(crate) async fn initialize_execution_history(
        &self,
        namespace: &str,
        tenant: &str,
        execution_id: &str,
    ) -> Result<(), GatewayError> {
        let counter = StateKey::new(
            namespace,
            tenant,
            KeyKind::Custom(EXEC_HISTORY_SEQ_KIND.into()),
            execution_id,
        );
        sequence::initialize(self.state.as_ref(), &counter).await?;
        Ok(())
    }

    /// Recreate secondary discovery for one active chain from its authoritative
    /// state. A chain record is written before its pending/ready indexes, so
    /// this is safe to repeat after an interrupted create, reset, or handoff.
    ///
    /// The index time comes from persisted state rather than the reconciliation
    /// clock: restarting must not make a delayed step, retry, or parked wait
    /// eligible early. Signal buffers are authoritative for an immediately
    /// wakeable signal wait.
    pub(crate) async fn repair_chain_discovery(
        &self,
        chain_state: &ChainState,
    ) -> Result<(), GatewayError> {
        if !chain_state.status.is_active() {
            return Ok(());
        }

        let pending_key = StateKey::new(
            chain_state.namespace.as_str(),
            chain_state.tenant.as_str(),
            KeyKind::PendingChains,
            &chain_state.chain_id,
        );
        let pending_value = serde_json::json!({
            "chain_id": &chain_state.chain_id,
            "chain_name": &chain_state.chain_name,
            "started_at": chain_state.started_at.to_rfc3339(),
        });
        self.state
            .set(&pending_key, &pending_value.to_string(), None)
            .await?;

        let now = self.clock.now();
        let ready_at = self.compute_repair_ready_at(chain_state, now).await?;
        if let Some(ready_at) = ready_at {
            self.state.index_chain_ready(&pending_key, ready_at).await?;
        } else {
            self.state.remove_chain_ready_index(&pending_key).await?;
        }
        Ok(())
    }

    async fn compute_running_step_ready_at(
        &self,
        chain_state: &ChainState,
    ) -> Result<i64, GatewayError> {
        let chain_config = self.execution_config(chain_state).await?.ok_or_else(|| {
            GatewayError::ChainError(format!(
                "chain configuration not found during discovery repair: {}",
                chain_state.chain_name
            ))
        })?;
        let step = chain_config
            .steps
            .get(chain_state.current_step)
            .ok_or_else(|| {
                GatewayError::ChainError("chain step missing during discovery repair".into())
            })?;
        let retry_delay = step.retry.as_ref().and_then(|retry| {
            let attempts = chain_state
                .step_attempts
                .get(chain_state.current_step)
                .copied()
                .unwrap_or_default();
            (attempts > 0
                && chain_state
                    .step_results
                    .get(chain_state.current_step)
                    .is_some_and(Option::is_none))
            .then(|| retry.compute_delay_ms(attempts))
        });
        let delay_ms = retry_delay.or_else(|| {
            step.delay_seconds
                .map(|seconds| seconds.saturating_mul(1_000))
        });
        Ok(
            delay_ms.map_or(chain_state.updated_at.timestamp_millis(), |delay| {
                chain_state
                    .updated_at
                    .timestamp_millis()
                    .saturating_add(i64::try_from(delay).unwrap_or(i64::MAX))
            }),
        )
    }

    async fn compute_repair_ready_at(
        &self,
        chain_state: &ChainState,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<Option<i64>, GatewayError> {
        let ready_at = match chain_state.status {
            ChainStatus::Running => Some(self.compute_running_step_ready_at(chain_state).await?),
            ChainStatus::WaitingTimer => match &chain_state.wait_state {
                Some(WaitState::Timer { fire_at, .. }) => {
                    Self::park_wake_at_ms(Some(*fire_at), chain_state.expires_at)
                }
                _ => Some(now.timestamp_millis()),
            },
            ChainStatus::WaitingSignal => match &chain_state.wait_state {
                Some(WaitState::Signal {
                    signal_name,
                    timeout_at,
                    ..
                }) => {
                    if self
                        .peek_buffered_signal(
                            chain_state.namespace.as_str(),
                            chain_state.tenant.as_str(),
                            &chain_state.chain_id,
                            signal_name,
                        )
                        .await?
                        .is_some()
                    {
                        Some(now.timestamp_millis())
                    } else {
                        Self::park_wake_at_ms(*timeout_at, chain_state.expires_at)
                    }
                }
                _ => Some(now.timestamp_millis()),
            },
            ChainStatus::WaitingWorker => match &chain_state.wait_state {
                Some(WaitState::Worker {
                    task_id,
                    timeout_at,
                    ..
                }) => {
                    // A task can settle after its source row is durable but
                    // before its chain wake survives. Requeue immediately so
                    // the normal wait path consumes the recorded result.
                    match self
                        .get_worker_task(
                            chain_state.namespace.as_str(),
                            chain_state.tenant.as_str(),
                            task_id,
                        )
                        .await?
                    {
                        Some(task) if !task.status.is_active() => Some(now.timestamp_millis()),
                        _ => Self::park_wake_at_ms(*timeout_at, chain_state.expires_at),
                    }
                }
                _ => Some(now.timestamp_millis()),
            },
            // Parent chains poll their child and a persisted parallel state
            // resumes any sub-steps that were interrupted after its durable
            // progress record was written.
            ChainStatus::WaitingSubChain => Self::park_wake_at_ms(
                Some(now + chrono::Duration::seconds(5)),
                chain_state.expires_at,
            ),
            ChainStatus::WaitingParallel => Some(now.timestamp_millis()),
            ChainStatus::WaitingProvider => match &chain_state.wait_state {
                Some(WaitState::Provider { next_poll_at, .. }) => {
                    Some(next_poll_at.timestamp_millis().max(now.timestamp_millis()))
                }
                _ => Some((now + chrono::Duration::seconds(5)).timestamp_millis()),
            },
            ChainStatus::Completed
            | ChainStatus::Failed
            | ChainStatus::Cancelled
            | ChainStatus::TimedOut => None,
        };
        Ok(ready_at)
    }
}
