//! Durable-execution support: per-execution event history, external
//! signals, search attributes, and cross-chain visibility queries.
//!
//! The history log lives in the state store under
//! `KeyKind::Custom("exec_history")` keyed by execution ID and is shared by
//! task chains and workflow executions, so `GET /v1/executions/{id}/history`
//! works uniformly for both.

pub(crate) mod recovery;
pub(crate) mod retention;
mod sequence;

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
const SIGNAL_BUFFER_TTL: Duration = Duration::from_secs(7 * 24 * 3600);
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
    fn execution_listing_key(chain: &ChainState) -> StateKey {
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
    #[allow(clippy::too_many_lines)]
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
            return Ok(0);
        }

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
    #[allow(clippy::too_many_lines)]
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
        let ready_at = match chain_state.status {
            ChainStatus::Running => {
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
                        GatewayError::ChainError(
                            "chain step missing during discovery repair".into(),
                        )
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
                Some(
                    delay_ms.map_or(chain_state.updated_at.timestamp_millis(), |delay| {
                        chain_state
                            .updated_at
                            .timestamp_millis()
                            .saturating_add(i64::try_from(delay).unwrap_or(i64::MAX))
                    }),
                )
            }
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
        if let Some(ready_at) = ready_at {
            self.state.index_chain_ready(&pending_key, ready_at).await?;
        } else {
            self.state.remove_chain_ready_index(&pending_key).await?;
        }
        Ok(())
    }

    pub(crate) async fn try_chain_cancellation_handoff(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
    ) {
        if let Err(error) =
            Box::pin(self.deliver_chain_cancellation_handoff(namespace, tenant, chain_id)).await
        {
            warn!(%error, %chain_id, "chain cancellation notification retained for retry");
        }
    }

    async fn claim_chain_cancellation_handoff(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
    ) -> Result<Option<ChainState>, GatewayError> {
        let chain_key = StateKey::new(namespace, tenant, KeyKind::Chain, chain_id);
        for _ in 0..MAX_CANCELLATION_HANDOFF_CAS_ATTEMPTS {
            let Some(mut chain) = self.get_chain_status(namespace, tenant, chain_id).await? else {
                return Ok(None);
            };
            if chain.status != ChainStatus::Cancelled {
                return Ok(None);
            }
            let Some(handoff) = chain.cancellation_handoff.as_mut() else {
                return Ok(None);
            };
            let now = self.clock.now();
            if handoff.completed_at.is_some() || handoff.lease_expires_at.is_some_and(|at| at > now)
            {
                return Ok(None);
            }
            handoff.lease_token = Some(uuid::Uuid::new_v4().to_string());
            handoff.lease_expires_at =
                Some(now + chrono::Duration::seconds(CANCELLATION_HANDOFF_LEASE_SECONDS));
            match self
                .persist_chain_state(&chain_key, &mut chain, self.completed_chain_ttl)
                .await
            {
                Ok(()) => return Ok(Some(chain)),
                Err(GatewayError::ChainError(message))
                    if message == "chain changed during update" => {}
                Err(error) => return Err(error),
            }
        }
        Err(GatewayError::ChainError(
            "cancellation notification claim contention".into(),
        ))
    }

    /// Only the current, unexpired claimant can release or acknowledge a
    /// cancellation notification delivery.
    async fn update_chain_cancellation_handoff(
        &self,
        chain: &ChainState,
        token: &str,
        delivered: bool,
    ) -> Result<(), GatewayError> {
        let chain_key = StateKey::new(
            chain.namespace.as_str(),
            chain.tenant.as_str(),
            KeyKind::Chain,
            &chain.chain_id,
        );
        for _ in 0..MAX_CANCELLATION_HANDOFF_CAS_ATTEMPTS {
            let Some(mut current) = self
                .get_chain_status(&chain.namespace, &chain.tenant, &chain.chain_id)
                .await?
            else {
                break;
            };
            if current.status != ChainStatus::Cancelled {
                break;
            }
            let Some(handoff) = current.cancellation_handoff.as_mut() else {
                break;
            };
            let now = self.clock.now();
            if handoff.lease_token.as_deref() != Some(token)
                || handoff.lease_expires_at.is_none_or(|at| at <= now)
            {
                break;
            }
            if delivered {
                handoff.completed_at = Some(now);
            }
            handoff.lease_token = None;
            handoff.lease_expires_at = None;
            match self
                .persist_chain_state(&chain_key, &mut current, self.completed_chain_ttl)
                .await
            {
                Ok(()) => return Ok(()),
                Err(GatewayError::ChainError(message))
                    if message == "chain changed during update" => {}
                Err(error) => return Err(error),
            }
        }
        Err(GatewayError::ChainError(
            "cancellation notification handoff ownership lost".into(),
        ))
    }

    async fn keep_chain_cancellation_handoff_lease(
        &self,
        chain: &ChainState,
        token: &str,
        delivery: impl Future<Output = Result<(), GatewayError>>,
    ) -> Result<(), GatewayError> {
        tokio::pin!(delivery);
        loop {
            tokio::select! {
                result = &mut delivery => return result,
                () = self.clock.sleep(Duration::from_secs(20)) => {
                    // A successful renewal preserves the claim without
                    // acknowledging it. The actual acknowledgement remains a
                    // separate CAS after provider execution.
                    self.renew_chain_cancellation_handoff_lease(chain, token).await?;
                }
            }
        }
    }

    async fn renew_chain_cancellation_handoff_lease(
        &self,
        chain: &ChainState,
        token: &str,
    ) -> Result<(), GatewayError> {
        let chain_key = StateKey::new(
            chain.namespace.as_str(),
            chain.tenant.as_str(),
            KeyKind::Chain,
            &chain.chain_id,
        );
        for _ in 0..MAX_CANCELLATION_HANDOFF_CAS_ATTEMPTS {
            let Some(mut current) = self
                .get_chain_status(&chain.namespace, &chain.tenant, &chain.chain_id)
                .await?
            else {
                break;
            };
            let Some(handoff) = current.cancellation_handoff.as_mut() else {
                break;
            };
            let now = self.clock.now();
            if current.status != ChainStatus::Cancelled
                || handoff.lease_token.as_deref() != Some(token)
                || handoff.lease_expires_at.is_none_or(|at| at <= now)
            {
                break;
            }
            handoff.lease_expires_at =
                Some(now + chrono::Duration::seconds(CANCELLATION_HANDOFF_LEASE_SECONDS));
            match self
                .persist_chain_state(&chain_key, &mut current, self.completed_chain_ttl)
                .await
            {
                Ok(()) => return Ok(()),
                Err(GatewayError::ChainError(message))
                    if message == "chain changed during update" => {}
                Err(error) => return Err(error),
            }
        }
        Err(GatewayError::ChainError(
            "cancellation notification handoff ownership lost".into(),
        ))
    }

    async fn deliver_chain_cancellation_handoff(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
    ) -> Result<bool, GatewayError> {
        let Some(chain) = self
            .claim_chain_cancellation_handoff(namespace, tenant, chain_id)
            .await?
        else {
            return Ok(false);
        };
        let handoff = chain
            .cancellation_handoff
            .as_ref()
            .expect("claimed cancellation handoff");
        let token = handoff
            .lease_token
            .as_deref()
            .expect("claimed handoff token");
        let mut notification = Action::new(
            namespace,
            tenant,
            handoff.provider.clone(),
            handoff.action_type.clone(),
            serde_json::json!({
                "chain_id": chain.chain_id,
                "chain_name": chain.chain_name,
                "cancel_reason": chain.cancel_reason,
                "cancelled_by": chain.cancelled_by,
                "current_step": chain.current_step,
                "total_steps": chain.total_steps,
                "cancelled_at": chain.updated_at.to_rfc3339(),
            }),
        );
        notification.id = handoff.delivery_id.clone().into();
        notification.created_at = chain.updated_at;
        let delivery = async {
            match self.dispatch(notification, None).await? {
                ActionOutcome::Failed(error) => Err(GatewayError::ChainError(format!(
                    "cancellation notification dispatch failed: {}",
                    error.message
                ))),
                ActionOutcome::Throttled { .. } | ActionOutcome::CircuitOpen { .. } => {
                    Err(GatewayError::ChainError(
                        "cancellation notification dispatch was not accepted".into(),
                    ))
                }
                _ => Ok(()),
            }
        };
        match Box::pin(self.keep_chain_cancellation_handoff_lease(&chain, token, delivery)).await {
            Ok(()) => {
                self.update_chain_cancellation_handoff(&chain, token, true)
                    .await?;
                Ok(true)
            }
            Err(error) => {
                if let Err(release_error) = self
                    .update_chain_cancellation_handoff(&chain, token, false)
                    .await
                {
                    warn!(%release_error, %chain_id, "failed to release cancellation notification claim");
                }
                Err(error)
            }
        }
    }

    pub(crate) fn terminal_chain_history_event(
        chain_state: &ChainState,
        outcome: &str,
    ) -> Option<ExecutionEventType> {
        let last_error = || {
            chain_state
                .step_results
                .iter()
                .rev()
                .flatten()
                .find_map(|result| result.error.clone())
                .unwrap_or_else(|| "chain failed".to_owned())
        };
        match outcome {
            "chain_completed" => Some(ExecutionEventType::ExecutionCompleted),
            "chain_failed" | "chain_definition_changed" => {
                Some(ExecutionEventType::ExecutionFailed {
                    error: last_error(),
                })
            }
            "chain_cancelled" => Some(ExecutionEventType::ExecutionCancelled {
                reason: chain_state.cancel_reason.clone(),
            }),
            "chain_timed_out" => Some(ExecutionEventType::ExecutionTimedOut),
            _ => None,
        }
    }

    pub(crate) fn persisted_terminal_chain_outcome(chain_state: &ChainState) -> Option<&str> {
        match chain_state.status {
            ChainStatus::Completed => Some("chain_completed"),
            ChainStatus::Failed => Some(
                chain_state
                    .terminal_outcome
                    .as_deref()
                    .unwrap_or("chain_failed"),
            ),
            ChainStatus::Cancelled => Some("chain_cancelled"),
            ChainStatus::TimedOut => Some("chain_timed_out"),
            _ => None,
        }
    }

    /// Ensure the terminal history event for this durable chain revision is
    /// present. The receipt owns the allocated event ID and payload, allowing
    /// recovery to finish an interrupted append without allocating a duplicate.
    #[allow(clippy::too_many_lines, clippy::single_match_else)]
    pub(crate) async fn append_chain_terminal_history(
        &self,
        chain_state: &ChainState,
        event: ExecutionEventType,
        ttl: Option<Duration>,
    ) -> Result<bool, GatewayError> {
        let Some(current) = self
            .get_chain_status(
                &chain_state.namespace,
                &chain_state.tenant,
                &chain_state.chain_id,
            )
            .await?
        else {
            return Ok(false);
        };
        if current.status.is_active()
            || current.status != chain_state.status
            || current
                .history_retention
                .as_ref()
                .map(|marker| &marker.intent_id)
                != chain_state
                    .history_retention
                    .as_ref()
                    .map(|marker| &marker.intent_id)
            || current
                .history_retention
                .as_ref()
                .is_some_and(|marker| !marker.applied)
        {
            return Ok(false);
        }
        let chain_state = &current;
        let revision = chain_state.state_version.ok_or_else(|| {
            GatewayError::ChainError("terminal chain state has no version".to_owned())
        })?;
        let revision = chain_state
            .history_retention
            .as_ref()
            .map_or_else(|| revision.to_string(), |marker| marker.intent_id.clone());
        self.append_chain_history_once(
            chain_state,
            event,
            ttl,
            EXEC_HISTORY_TERMINAL_KIND,
            &revision,
            self.clock.now(),
        )
        .await
    }

    /// Receipt-backed start event for a prepared durable admission. The stable
    /// revision is one even when recovery discovers an already advanced chain.
    pub(crate) async fn append_admitted_chain_start_history(
        &self,
        state: &ChainState,
    ) -> Result<bool, GatewayError> {
        self.append_chain_history_once(
            state,
            ExecutionEventType::ExecutionStarted {
                name: state.chain_name.clone(),
                version: state.chain_version,
                input: state.origin_action.payload.clone(),
            },
            None,
            "exec_history_admission",
            "1",
            state.started_at,
        )
        .await
    }

    #[allow(clippy::too_many_lines, clippy::single_match_else)]
    async fn append_chain_history_once(
        &self,
        chain_state: &ChainState,
        event: ExecutionEventType,
        _ttl: Option<Duration>,
        receipt_kind: &str,
        revision: &str,
        event_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<bool, GatewayError> {
        let receipt_key = StateKey::new(
            chain_state.namespace.as_str(),
            chain_state.tenant.as_str(),
            KeyKind::Custom(receipt_kind.into()),
            format!("{}:{revision}", chain_state.chain_id),
        );
        let receipt = match self.state.get(&receipt_key).await? {
            Some(raw) => {
                let json = self.decrypt_state_value(&raw)?;
                serde_json::from_str(&json).map_err(|error| {
                    GatewayError::ChainError(format!(
                        "failed to deserialize chain history receipt: {error}"
                    ))
                })?
            }
            None => {
                let counter_key = StateKey::new(
                    chain_state.namespace.as_str(),
                    chain_state.tenant.as_str(),
                    KeyKind::Custom(EXEC_HISTORY_SEQ_KIND.into()),
                    &chain_state.chain_id,
                );
                let event_id = sequence::allocate(self.state.as_ref(), &counter_key).await?;
                let receipt = HistoryEventReceipt {
                    event: acteon_core::ExecutionEvent {
                        event_id,
                        timestamp: event_at,
                        event,
                    },
                };
                let json = serde_json::to_string(&receipt).map_err(|error| {
                    GatewayError::ChainError(format!(
                        "failed to serialize chain history receipt: {error}"
                    ))
                })?;
                let stored = self.encrypt_state_value(&json)?;
                if self
                    .state
                    .check_and_set(&receipt_key, &stored, None)
                    .await?
                {
                    receipt
                } else {
                    let raw = self.state.get(&receipt_key).await?.ok_or_else(|| {
                        GatewayError::ChainError(
                            "chain history receipt disappeared during append".to_owned(),
                        )
                    })?;
                    let json = self.decrypt_state_value(&raw)?;
                    serde_json::from_str(&json).map_err(|error| {
                        GatewayError::ChainError(format!(
                            "failed to deserialize chain history receipt: {error}"
                        ))
                    })?
                }
            }
        };
        let event_key = StateKey::new(
            chain_state.namespace.as_str(),
            chain_state.tenant.as_str(),
            KeyKind::Custom(EXEC_HISTORY_KIND.into()),
            format!("{}:{:08}", chain_state.chain_id, receipt.event.event_id),
        );
        let membership = chain_state
            .history_retention
            .as_ref()
            .filter(|marker| marker.applied)
            .map(|marker| {
                retention::EventRetention::new(
                    StateKey::new(
                        chain_state.namespace.as_str(),
                        chain_state.tenant.as_str(),
                        KeyKind::Chain,
                        &chain_state.chain_id,
                    ),
                    marker.intent_id.clone(),
                )
            });
        let stored_event = retention::StoredHistoryEvent {
            event: receipt.event.clone(),
            retention: membership,
        };
        let json = serde_json::to_string(&stored_event).map_err(|error| {
            GatewayError::ChainError(format!(
                "failed to serialize execution history event: {error}"
            ))
        })?;
        let stored = self.encrypt_state_value(&json)?;
        let appended = self.state.check_and_set(&event_key, &stored, None).await?;
        Ok(appended)
    }

    /// Append an event to an execution's history log. Best-effort: failures
    /// are logged but never propagate, so a history outage cannot fail the
    /// execution itself.
    ///
    /// Storage is append-only: each event lives under its own key
    /// (`{execution_id}:{seq:08}`) with the sequence allocated by an atomic
    /// counter, so sequence allocation is bounded independently of history length.
    /// The counter remains durable to prevent ID reuse by delayed operations.
    /// Appends without an explicit TTL join an applied native retention intent;
    /// reads hide them at its deadline while bounded cleanup reclaims them.
    /// An explicit TTL publishes or extends one stable intent for the execution;
    /// it never rewrites prior event rows. Receipt-owned history ignores it.
    /// Appends after known native owner expiry are dropped. Receipt-owned chain
    /// history ignores an explicit TTL. Scope lookup failures are best-effort
    /// drops, like sequence or storage failures.
    /// `ttl` remains an API compatibility parameter and now controls logical
    /// visibility plus bounded physical cleanup through that intent.
    pub async fn append_execution_history(
        &self,
        namespace: &str,
        tenant: &str,
        execution_id: &str,
        event: ExecutionEventType,
        ttl: Option<Duration>,
    ) {
        let counter_key = StateKey::new(
            namespace,
            tenant,
            KeyKind::Custom(EXEC_HISTORY_SEQ_KIND.into()),
            execution_id,
        );
        let event_id = match sequence::allocate(self.state.as_ref(), &counter_key).await {
            Ok(event_id) => event_id,
            Err(e) => {
                warn!(execution_id, error = %e, "failed to allocate history sequence; event dropped");
                return;
            }
        };

        if event_id > acteon_core::MAX_HISTORY_EVENTS as u64 && !event.is_terminal() {
            warn!(
                execution_id,
                "execution history at capacity; non-terminal event dropped"
            );
            return;
        }

        let scope = match Box::pin(self.history_append_scope(namespace, tenant, execution_id)).await
        {
            Ok(scope) => scope,
            Err(error) => {
                warn!(execution_id, %error, "failed to resolve history retention; event dropped");
                return;
            }
        };
        let membership = match scope {
            retention::AppendScope::Protected => None,
            retention::AppendScope::Gone => return,
            retention::AppendScope::Retained(membership) if ttl.is_none() => Some(membership),
            retention::AppendScope::Open | retention::AppendScope::Retained(_) => {
                if let Some(ttl) = ttl {
                    match retention::prepare_explicit(
                        self,
                        namespace,
                        tenant,
                        execution_id,
                        event_id,
                        ttl,
                    )
                    .await
                    {
                        Ok(membership) => Some(membership),
                        Err(error) => {
                            warn!(execution_id, %error, "failed to prepare explicit history retention; event dropped");
                            return;
                        }
                    }
                } else {
                    None
                }
            }
        };
        let entry = retention::StoredHistoryEvent {
            event: acteon_core::ExecutionEvent {
                event_id,
                timestamp: self.clock.now(),
                event,
            },
            retention: membership,
        };
        let json = match serde_json::to_string(&entry) {
            Ok(json) => json,
            Err(e) => {
                warn!(execution_id, error = %e, "failed to serialize execution history event");
                return;
            }
        };
        let stored = match self.encrypt_state_value(&json) {
            Ok(v) => v,
            Err(e) => {
                warn!(execution_id, error = %e, "failed to encrypt execution history event");
                return;
            }
        };
        let event_key = StateKey::new(
            namespace,
            tenant,
            KeyKind::Custom(EXEC_HISTORY_KIND.into()),
            format!("{execution_id}:{event_id:08}"),
        );
        if let Err(e) = self.state.set(&event_key, &stored, None).await {
            warn!(execution_id, error = %e, "failed to persist execution history event");
        }
    }

    /// Load the history log for an execution (events ordered by sequence).
    /// Returns an empty history when none has been recorded.
    /// Events with internal retention membership and untagged rows within an
    /// explicit or native seal are hidden at the intent deadline. Older records
    /// written with backend TTL retain that behavior. This response still loads
    /// the whole log; intent deadlines are cached within the read.
    pub async fn get_execution_history(
        &self,
        namespace: &str,
        tenant: &str,
        execution_id: &str,
    ) -> Result<ExecutionHistory, GatewayError> {
        Ok(self
            .get_execution_history_page(
                namespace,
                tenant,
                execution_id,
                None,
                acteon_core::MAX_HISTORY_EVENTS + 1,
            )
            .await?
            .history)
    }

    /// Read a bounded history page. The continuation is the backend's opaque
    /// page-boundary token; restart may repeat the current traversal but cannot
    /// grant authority or create an execution effect.
    pub async fn get_execution_history_page(
        &self,
        namespace: &str,
        tenant: &str,
        execution_id: &str,
        initial_cursor: Option<String>,
        requested_limit: usize,
    ) -> Result<ExecutionHistoryPage, GatewayError> {
        let hard_limit = acteon_core::MAX_HISTORY_EVENTS + 1;
        let limit = requested_limit.clamp(1, hard_limit);
        let explicit = retention::explicit_intent(self, namespace, tenant, execution_id).await?;
        let native = retention::native_intent(self, namespace, tenant, execution_id).await?;
        let explicit_expired = explicit
            .as_ref()
            .is_some_and(|intent| intent.expires_at <= self.clock.now());
        let native_expired = native
            .as_ref()
            .is_some_and(|intent| intent.expires_at <= self.clock.now());
        let mut events = Vec::with_capacity(limit);
        let mut retention_cache = HashMap::new();
        let mut cursor = initial_cursor;
        let mut examined = 0usize;
        loop {
            if events.len() >= limit || examined >= hard_limit {
                break;
            }
            let storage_limit = (limit - events.len()).min(256).min(hard_limit - examined);
            let page = self
                .state
                .scan_keys_page_bounded(
                    namespace,
                    tenant,
                    KeyKind::Custom(EXEC_HISTORY_KIND.into()),
                    Some(&format!("{execution_id}:")),
                    cursor.as_deref(),
                    storage_limit,
                )
                .await?;
            examined = examined.saturating_add(page.examined);
            cursor = page.next_cursor;
            for (canonical, raw) in page.entries {
                let json = self.decrypt_state_value(&raw)?;
                let stored: retention::StoredHistoryEvent =
                    serde_json::from_str(&json).map_err(|error| {
                        GatewayError::ChainError(format!(
                            "failed to deserialize execution history: {error}"
                        ))
                    })?;
                let sequence = canonical
                    .rsplit(':')
                    .next()
                    .and_then(|sequence| sequence.parse::<u64>().ok());
                if (explicit_expired
                    && explicit.as_ref().is_some_and(|intent| {
                        sequence.is_some_and(|sequence| sequence <= intent.high_water)
                    }))
                    || (native_expired
                        && native.as_ref().is_some_and(|intent| {
                            sequence.is_some_and(|sequence| sequence <= intent.high_water)
                        }))
                {
                    continue;
                }
                if let Some(membership) = &stored.retention {
                    let key = membership.key(namespace, tenant, execution_id)?;
                    if membership.expired(self, &key, &mut retention_cache).await? {
                        continue;
                    }
                }
                events.push(stored.event);
            }
            if cursor.is_none() {
                break;
            }
        }
        Ok(ExecutionHistoryPage {
            history: ExecutionHistory { events },
            next_cursor: cursor,
            examined,
        })
    }

    /// Persist the definition an execution pins at start. Write-once per
    /// `{name}@{version}`: definitions are immutable per version, so a
    /// concurrent start of the same version is a no-op.
    ///
    /// Pinned definitions are never expired: an execution may sleep for
    /// months and must still resolve the version it started with.
    pub(crate) async fn pin_chain_definition(
        &self,
        namespace: &str,
        tenant: &str,
        config: &acteon_core::ChainConfig,
    ) -> Result<(), GatewayError> {
        let key = StateKey::new(
            namespace,
            tenant,
            KeyKind::Custom(PINNED_CHAIN_DEF_KIND.into()),
            format!("{}@{}", config.name, config.version),
        );
        let json = serde_json::to_string(config).map_err(|e| {
            GatewayError::ChainError(format!("failed to serialize chain definition: {e}"))
        })?;
        let stored = self.encrypt_state_value(&json)?;
        self.state.check_and_set(&key, &stored, None).await?;
        Ok(())
    }

    /// Garbage-collect pinned chain definitions that nothing can resolve
    /// anymore. Returns the number of entries deleted.
    ///
    /// A pinned `{name}@{version}` entry is deleted only when **both** hold:
    ///
    /// - no chain state (active, or terminal but not yet expired) in that
    ///   namespace/tenant still references `(name, version)` — terminal
    ///   states keep resolving their definition for detail/history
    ///   endpoints until their TTL reaps them, so they count as references;
    /// - the version is older than `current - 1` for the registry's
    ///   definition of that name. New executions always pin the *current*
    ///   registry version, so keeping the latest version closes the
    ///   pin-then-persist window (a pin written mid-GC is never a delete
    ///   candidate); keeping `current - 1` additionally covers an execution
    ///   that read the definition just before an update and persists its
    ///   first state just after the reference scan.
    ///
    /// Conservative on read failures: if any chain state cannot be
    /// decrypted or parsed, the cycle aborts without deleting anything —
    /// that record might be the only reference to a candidate.
    pub async fn gc_pinned_definitions(&self) -> Result<usize, GatewayError> {
        let pinned = self
            .state
            .scan_keys_by_kind(KeyKind::Custom(PINNED_CHAIN_DEF_KIND.into()))
            .await?;
        if pinned.is_empty() {
            return Ok(0);
        }

        // Read the registry versions BEFORE the reference scan: a version
        // that becomes non-current during the scan stays protected for
        // this cycle and is reconsidered on the next one.
        let current_versions: HashMap<String, u64> = self.chain_domain.current_versions();

        // Reference set: every (namespace, tenant, name, version) some
        // chain state still resolves.
        let mut referenced: std::collections::HashSet<(String, String, String, u64)> =
            std::collections::HashSet::new();
        for (key, raw) in self.state.scan_keys_by_kind(KeyKind::Chain).await? {
            // Canonical key: {namespace}:{tenant}:chain:{chain_id}
            let parts: Vec<&str> = key.splitn(4, ':').collect();
            if parts.len() < 4 {
                continue;
            }
            let json = self.decrypt_state_value(&raw).map_err(|e| {
                GatewayError::ChainError(format!(
                    "pinned-definition GC aborted: failed to decrypt chain state {key}: {e}"
                ))
            })?;
            let value: serde_json::Value = serde_json::from_str(&json).map_err(|e| {
                GatewayError::ChainError(format!(
                    "pinned-definition GC aborted: failed to parse chain state {key}: {e}"
                ))
            })?;
            let Some(name) = value.get("chain_name").and_then(|v| v.as_str()) else {
                continue;
            };
            // Pre-versioning states deserialize with the version default.
            let version = value
                .get("chain_version")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(1);
            referenced.insert((
                parts[0].to_owned(),
                parts[1].to_owned(),
                name.to_owned(),
                version,
            ));
        }

        let mut deleted = 0usize;
        for (key, _) in pinned {
            // Canonical key: {namespace}:{tenant}:chain_def_pinned:{name}@{version}
            let parts: Vec<&str> = key.splitn(4, ':').collect();
            if parts.len() < 4 {
                continue;
            }
            let (namespace, tenant, id) = (parts[0], parts[1], parts[3]);
            // The version is numeric and names may contain `@`, so split on
            // the LAST `@`. Unparseable ids are kept (never delete what we
            // don't understand).
            let Some((name, version)) = id.rsplit_once('@') else {
                continue;
            };
            let Ok(version) = version.parse::<u64>() else {
                continue;
            };
            if let Some(&current) = current_versions.get(name)
                && version.saturating_add(1) >= current
            {
                continue; // current or current-1 (or ahead of the registry)
            }
            if referenced.contains(&(
                namespace.to_owned(),
                tenant.to_owned(),
                name.to_owned(),
                version,
            )) {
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
                Err(e) => {
                    warn!(key = %key, error = %e, "failed to delete unreferenced pinned definition");
                }
            }
        }
        if deleted > 0 {
            debug!(deleted, "pinned-definition GC removed unreferenced entries");
        }
        Ok(deleted)
    }

    /// Resolve the definition an execution runs against, in order:
    /// process-local cache → pinned-definition store → the legacy snapshot
    /// embedded in pre-store executions → the live registry (pre-pinning
    /// executions only).
    pub async fn execution_config(
        &self,
        chain_state: &ChainState,
    ) -> Result<Option<acteon_core::ChainConfig>, GatewayError> {
        // Legacy executions (created before the pinned store) carry the
        // snapshot inline; honor it verbatim.
        if let Some(snapshot) = chain_state.config_snapshot.as_deref() {
            return Ok(Some(snapshot.clone()));
        }

        let cache_key = (
            chain_state.namespace.clone(),
            chain_state.tenant.clone(),
            chain_state.chain_name.clone(),
            chain_state.chain_version,
        );
        if let Some(config) = self.chain_domain.pinned(&cache_key) {
            return Ok(Some((*config).clone()));
        }

        let key = StateKey::new(
            chain_state.namespace.as_str(),
            chain_state.tenant.as_str(),
            KeyKind::Custom(PINNED_CHAIN_DEF_KIND.into()),
            format!("{}@{}", chain_state.chain_name, chain_state.chain_version),
        );
        if let Some(raw) = self.state.get(&key).await? {
            let json = self.decrypt_state_value(&raw)?;
            let config: acteon_core::ChainConfig = serde_json::from_str(&json).map_err(|e| {
                GatewayError::ChainError(format!(
                    "failed to deserialize pinned chain definition: {e}"
                ))
            })?;
            self.chain_domain.cache_pinned(
                cache_key,
                std::sync::Arc::new(config.clone()),
                PINNED_CONFIG_CACHE_CAP,
            );
            return Ok(Some(config));
        }

        // Pre-pinning executions (no snapshot, no store entry): fall back
        // to the live registry, matching their original behavior.
        Ok(self.chain_domain.get(&chain_state.chain_name))
    }

    /// Deliver an external signal to a chain execution.
    ///
    /// The signal is buffered durably; if the chain is currently paused on a
    /// `wait_for_signal` step for this signal it is woken immediately,
    /// otherwise the buffered signal is consumed when the chain reaches the
    /// wait step.
    pub async fn signal_chain(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        signal_name: &str,
        payload: serde_json::Value,
    ) -> Result<(), GatewayError> {
        if signal_name.is_empty() {
            return Err(GatewayError::ChainError(
                "signal name must not be empty".into(),
            ));
        }

        let lock_name = format!("chain:{chain_id}");
        let guard = self
            .lock
            .acquire(&lock_name, Duration::from_secs(30), Duration::from_secs(5))
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;

        let result = self
            .signal_chain_locked(namespace, tenant, chain_id, signal_name, payload)
            .await;

        guard
            .release()
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
        result
    }

    async fn signal_chain_locked(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        signal_name: &str,
        payload: serde_json::Value,
    ) -> Result<(), GatewayError> {
        let chain_state = self
            .get_chain_status(namespace, tenant, chain_id)
            .await?
            .ok_or_else(|| GatewayError::ChainError(format!("chain not found: {chain_id}")))?;

        if !chain_state.status.is_active() {
            return Err(GatewayError::ChainError(format!(
                "chain is not active (status: {:?})",
                chain_state.status
            )));
        }

        // Buffer the signal durably (FIFO) so every delivery is consumed
        // even if the chain has not reached the wait step yet — a second
        // signal must never overwrite the first. Appends happen under the
        // chain lock, so read-modify-write is safe.
        let buffer_key = signal_buffer_key(namespace, tenant, chain_id, signal_name);
        let mut buffered = self.read_signal_buffer(&buffer_key).await?;
        buffered.push(payload.clone());
        let buffer_json = serde_json::to_string(&buffered).map_err(|e| {
            GatewayError::ChainError(format!("failed to serialize signal buffer: {e}"))
        })?;
        self.state
            .set(&buffer_key, &buffer_json, Some(SIGNAL_BUFFER_TTL))
            .await?;

        self.append_execution_history(
            namespace,
            tenant,
            chain_id,
            ExecutionEventType::SignalReceived {
                signal_name: signal_name.to_owned(),
                payload,
            },
            None,
        )
        .await;

        // Wake the chain only when it is paused waiting for this signal.
        // (Waking a timer wait would be a no-op re-index; waking a running
        // chain is unnecessary — the buffered signal is consumed when the
        // wait step is reached.)
        let waiting_for_this_signal = matches!(
            &chain_state.wait_state,
            Some(WaitState::Signal { signal_name: awaited, .. }) if awaited == signal_name
        ) && chain_state.status == ChainStatus::WaitingSignal;

        if waiting_for_this_signal {
            let pending_key = StateKey::new(namespace, tenant, KeyKind::PendingChains, chain_id);
            self.state
                .index_chain_ready(&pending_key, self.clock.now().timestamp_millis())
                .await?;
            debug!(chain_id, signal_name, "signal delivered; chain woken");
        } else {
            debug!(
                chain_id,
                signal_name, "signal buffered for later consumption"
            );
        }

        Ok(())
    }

    /// Read the FIFO signal buffer (oldest first). Tolerates the legacy
    /// single-payload format by wrapping it in a one-element buffer.
    async fn read_signal_buffer(
        &self,
        buffer_key: &StateKey,
    ) -> Result<Vec<serde_json::Value>, GatewayError> {
        match self.state.get(buffer_key).await? {
            Some(raw) => {
                let value: serde_json::Value =
                    serde_json::from_str(&raw).unwrap_or(serde_json::Value::String(raw));
                Ok(match value {
                    serde_json::Value::Array(items) => items,
                    single => vec![single],
                })
            }
            None => Ok(Vec::new()),
        }
    }

    /// Peek the oldest buffered signal without consuming it. The caller
    /// pops it with [`Gateway::pop_buffered_signal`] only after the chain
    /// state recording its consumption has been persisted, so a crash in
    /// between re-delivers the signal instead of losing it.
    pub(crate) async fn peek_buffered_signal(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        signal_name: &str,
    ) -> Result<Option<serde_json::Value>, GatewayError> {
        let buffer_key = signal_buffer_key(namespace, tenant, chain_id, signal_name);
        Ok(self
            .read_signal_buffer(&buffer_key)
            .await?
            .into_iter()
            .next())
    }

    /// Remove the oldest buffered signal (after its consumption has been
    /// durably recorded). Best-effort: a failure leaves the signal for
    /// at-least-once re-delivery.
    pub(crate) async fn pop_buffered_signal(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        signal_name: &str,
    ) {
        let buffer_key = signal_buffer_key(namespace, tenant, chain_id, signal_name);
        let Ok(mut buffered) = self.read_signal_buffer(&buffer_key).await else {
            return;
        };
        if buffered.is_empty() {
            return;
        }
        buffered.remove(0);
        if buffered.is_empty() {
            let _ = self.state.delete(&buffer_key).await;
        } else if let Ok(json) = serde_json::to_string(&buffered) {
            let _ = self
                .state
                .set(&buffer_key, &json, Some(SIGNAL_BUFFER_TTL))
                .await;
        }
    }

    /// Merge search attributes into an execution. Existing keys are
    /// overwritten; other keys are preserved.
    pub async fn upsert_search_attributes(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        attributes: HashMap<String, serde_json::Value>,
    ) -> Result<ChainState, GatewayError> {
        let lock_name = format!("chain:{chain_id}");
        let guard = self
            .lock
            .acquire(&lock_name, Duration::from_secs(30), Duration::from_secs(5))
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;

        let result: Result<ChainState, GatewayError> = async {
            let mut chain_state = self
                .get_chain_status(namespace, tenant, chain_id)
                .await?
                .ok_or_else(|| GatewayError::ChainError(format!("chain not found: {chain_id}")))?;

            chain_state
                .search_attributes
                .extend(attributes.iter().map(|(k, v)| (k.clone(), v.clone())));
            chain_state.updated_at = self.clock.now();

            let ttl = if chain_state.status.is_active() {
                None
            } else {
                self.completed_chain_ttl
            };
            let chain_key = StateKey::new(namespace, tenant, KeyKind::Chain, chain_id);
            self.persist_chain_state(&chain_key, &mut chain_state, ttl)
                .await?;

            self.append_execution_history(
                namespace,
                tenant,
                chain_id,
                ExecutionEventType::SearchAttributesUpserted { attributes },
                None,
            )
            .await;

            Ok(chain_state)
        }
        .await;

        guard
            .release()
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
        result
    }

    /// Reset a chain execution to re-run from an earlier step.
    ///
    /// Works on terminal executions (completed, failed, cancelled, timed
    /// out) and on paused ones — any in-flight wait is abandoned (a pending
    /// worker task is cancelled best-effort). Step results from the reset
    /// point onward are discarded; results of steps executed *before* the
    /// target step on the recorded execution path are preserved, so
    /// `{{steps.NAME.*}}` templates keep resolving.
    ///
    /// The target step must exist in the execution's pinned definition and
    /// must have been reached by the original run.
    #[allow(clippy::too_many_lines)]
    pub async fn reset_execution(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        target_step: &str,
        reason: Option<String>,
    ) -> Result<ChainState, GatewayError> {
        let lock_name = format!("chain:{chain_id}");
        let guard = self
            .lock
            .acquire(&lock_name, Duration::from_secs(30), Duration::from_secs(5))
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;

        let result: Result<ChainState, GatewayError> = async {
            let mut chain_state = self
                .get_chain_status(namespace, tenant, chain_id)
                .await?
                .ok_or_else(|| GatewayError::ChainError(format!("chain not found: {chain_id}")))?;

            let chain_config = self.execution_config(&chain_state).await?.ok_or_else(|| {
                GatewayError::ChainError(format!(
                    "chain configuration not found: {}",
                    chain_state.chain_name
                ))
            })?;

            let target_idx = chain_config
                .steps
                .iter()
                .position(|s| s.name == target_step)
                .ok_or_else(|| {
                    GatewayError::ChainError(format!(
                        "step `{target_step}` not found in chain `{}`",
                        chain_state.chain_name
                    ))
                })?;

            // The path records every visited step (linear and branched), so
            // membership is the single correct reached-check; an index
            // comparison would wrongly admit branch-skipped steps and leave
            // stale post-reset results behind.
            let reached = chain_state.execution_path.iter().any(|n| n == target_step);
            if !reached {
                return Err(GatewayError::ChainError(format!(
                    "cannot reset to step `{target_step}`: the execution never reached it"
                )));
            }

            // Abandon any in-flight wait. A pending worker task is cancelled
            // so a late completion can't race the reset (the resume hook
            // also checks the wait state, so this is belt-and-braces).
            if let Some(WaitState::Worker { task_id, .. }) = &chain_state.wait_state {
                let task_id = task_id.clone();
                let _ = self.cancel_worker_task(namespace, tenant, &task_id).await;
            }
            chain_state.wait_state = None;

            // Keep only the part of the execution path strictly before the
            // first occurrence of the target step; results of those steps
            // are preserved, everything else is cleared for re-execution.
            let cut = chain_state
                .execution_path
                .iter()
                .position(|n| n == target_step)
                .unwrap_or(chain_state.execution_path.len());
            chain_state.execution_path.truncate(cut);
            let kept: std::collections::HashSet<&str> = chain_state
                .execution_path
                .iter()
                .map(String::as_str)
                .collect();
            for (i, step) in chain_config.steps.iter().enumerate() {
                if kept.contains(step.name.as_str()) {
                    continue;
                }
                if let Some(slot) = chain_state.step_results.get_mut(i) {
                    *slot = None;
                }
                if let Some(attempts) = chain_state.step_attempts.get_mut(i) {
                    *attempts = 0;
                }
                if let Some(history) = chain_state.step_history.get_mut(i) {
                    history.clear();
                }
            }

            let now = self.clock.now();
            chain_state.execution_path.push(target_step.to_owned());
            chain_state.current_step = target_idx;
            chain_state.status = ChainStatus::Running;
            chain_state.terminal_outcome = None;
            chain_state.cancel_reason = None;
            chain_state.cancelled_by = None;
            chain_state.updated_at = now;
            // An already-expired deadline would immediately time the
            // execution out again; restart the timeout window instead.
            #[allow(clippy::cast_possible_wrap)]
            if let (Some(expires_at), Some(timeout)) =
                (chain_state.expires_at, chain_config.timeout_seconds)
                && expires_at <= now
            {
                chain_state.expires_at = Some(now + chrono::Duration::seconds(timeout as i64));
            }

            let chain_key = StateKey::new(namespace, tenant, KeyKind::Chain, chain_id);
            self.persist_chain_state(&chain_key, &mut chain_state, None)
                .await?;

            // Terminal executions were removed from the pending index;
            // re-register so the background advancer drives the re-run.
            let pending_key = StateKey::new(namespace, tenant, KeyKind::PendingChains, chain_id);
            let pending_val = serde_json::json!({
                "chain_id": chain_id,
                "chain_name": chain_state.chain_name,
                "started_at": chain_state.started_at.to_rfc3339(),
            });
            self.state
                .set(&pending_key, &pending_val.to_string(), None)
                .await?;
            // Honor the target step's configured delay, as a normal
            // advancement would.
            #[allow(clippy::cast_possible_wrap)]
            let ready_at = chain_config.steps[target_idx]
                .delay_seconds
                .map_or(now.timestamp_millis(), |d| {
                    now.timestamp_millis() + (d as i64) * 1000
                });
            self.state.index_chain_ready(&pending_key, ready_at).await?;

            self.append_execution_history(
                namespace,
                tenant,
                chain_id,
                ExecutionEventType::ExecutionReset {
                    step_name: target_step.to_owned(),
                    step_index: target_idx,
                    reason,
                },
                None,
            )
            .await;

            debug!(
                chain_id,
                target_step, target_idx, "execution reset; re-running from step"
            );
            Ok(chain_state)
        }
        .await;

        guard
            .release()
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
        result
    }

    /// List chain executions for visibility queries, including terminal
    /// executions (unlike [`Gateway::list_chains`], which only scans the
    /// pending index). This compatibility adapter returns one bounded page;
    /// callers that need to continue should use [`Self::list_executions_page`].
    pub async fn list_executions(
        &self,
        namespace: &str,
        tenant: &str,
        filter: &ExecutionFilter,
    ) -> Result<Vec<ChainState>, GatewayError> {
        Ok(self
            .list_executions_page(namespace, tenant, filter)
            .await?
            .executions)
    }

    /// Query the durable newest-first projection with fixed storage and memory
    /// bounds. Selective filters may return fewer than `limit`; `next_cursor`
    /// continues from the exact backend page boundary.
    pub async fn list_executions_page(
        &self,
        namespace: &str,
        tenant: &str,
        filter: &ExecutionFilter,
    ) -> Result<ExecutionPage, GatewayError> {
        let limit = filter
            .limit
            .unwrap_or(MAX_EXECUTION_QUERY_LIMIT)
            .clamp(1, MAX_EXECUTION_QUERY_LIMIT);
        let mut executions = Vec::new();
        let mut cursor = filter.cursor.clone();
        let mut examined = 0usize;
        loop {
            if executions.len() >= limit || examined >= MAX_EXECUTION_QUERY_EXAMINED {
                break;
            }
            let storage_limit = (limit - executions.len())
                .min(100)
                .min(MAX_EXECUTION_QUERY_EXAMINED - examined);
            let page = self
                .state
                .scan_keys_page_bounded(
                    namespace,
                    tenant,
                    KeyKind::Custom(EXECUTION_LISTING_KIND.into()),
                    None,
                    cursor.as_deref(),
                    storage_limit,
                )
                .await?;
            examined = examined.saturating_add(page.examined);
            cursor = page.next_cursor;
            for (_, execution_id) in page.entries {
                let key = StateKey::new(namespace, tenant, KeyKind::Chain, execution_id);
                let Some(raw) = self.state.get(&key).await? else {
                    continue;
                };
                let Ok(json) = self.decrypt_state_value(&raw) else {
                    continue;
                };
                let Ok(state) = serde_json::from_str::<ChainState>(&json) else {
                    continue;
                };
                if state.namespace != namespace || state.tenant != tenant {
                    continue;
                }
                if let Some(ref name) = filter.chain_name
                    && &state.chain_name != name
                {
                    continue;
                }
                if let Some(ref status) = filter.status
                    && &state.status != status
                {
                    continue;
                }
                if let Some(after) = filter.started_after
                    && state.started_at < after
                {
                    continue;
                }
                if let Some(before) = filter.started_before
                    && state.started_at > before
                {
                    continue;
                }
                let attrs_match = filter.attributes.iter().all(|(key, expected)| {
                    state
                        .search_attributes
                        .get(key)
                        .is_some_and(|value| match value {
                            serde_json::Value::String(value) => value == expected,
                            other => &other.to_string() == expected,
                        })
                });
                if attrs_match {
                    executions.push(state);
                }
            }
            if cursor.is_none() {
                break;
            }
        }
        Ok(ExecutionPage {
            executions,
            next_cursor: cursor,
            examined,
        })
    }
}
