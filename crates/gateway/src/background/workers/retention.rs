use std::collections::HashMap;

use acteon_core::RetentionPolicy;
use acteon_crypto::PayloadEncryptor;
use acteon_state::{
    KeyKind, StateError, StateKey, StateStore,
    scan::{ScanBudget, ScanProgress},
};
use acteon_time::Clock;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use super::super::BackgroundProcessor;
use crate::GatewayMetrics;

type Error = Box<dyn std::error::Error + Send + Sync>;

/// Policy pages are staged until a complete validated traversal is available.
/// Record cursors are independent: neither population must fit in one turn.
#[derive(Default)]
pub(crate) struct RetentionProgress {
    policies: ScanProgress,
    staged: HashMap<String, RetentionPolicy>,
    staged_sources: HashMap<String, StateKey>,
    sources: HashMap<String, StateKey>,
    invalid: bool,
    chains: ScanProgress,
    events: ScanProgress,
}

impl BackgroundProcessor {
    pub(crate) async fn run_retention_reaper(&mut self) -> Result<(), Error> {
        self.refresh_retention_policies().await?;
        if self.retention_policies.is_empty() || self.shutdown.is_cancelled() {
            return Ok(());
        }
        let context = RetentionContext {
            state: self.state.as_ref(),
            clock: self.clock.as_ref(),
            encryptor: self.payload_encryptor.as_deref(),
            metrics: self.metrics.as_ref(),
            sources: &self.retention_progress.sources,
            shutdown: &self.shutdown,
        };
        // Attempt the independent event population even if the chain page read
        // fails. Every admitted row reloads its current policy and value.
        let chains = if self
            .retention_policies
            .values()
            .any(|policy| policy.state_ttl_seconds.is_some() || policy.compliance_hold)
        {
            context
                .reap(
                    KeyKind::Chain,
                    &mut self.retention_progress.chains,
                    self.config.recovery_budget,
                )
                .await
        } else {
            Ok(())
        };
        let events = if self
            .retention_policies
            .values()
            .any(|policy| policy.event_ttl_seconds.is_some() || policy.compliance_hold)
        {
            context
                .reap(
                    KeyKind::EventState,
                    &mut self.retention_progress.events,
                    self.config.recovery_budget,
                )
                .await
        } else {
            Ok(())
        };
        chains?;
        events
    }

    async fn refresh_retention_policies(&mut self) -> Result<(), Error> {
        let started = tokio::time::Instant::now();
        let state = &self.state;
        let progress = &mut self.retention_progress;
        let mut tick = progress.policies.tick(self.config.recovery_budget)?;
        loop {
            let entry = tokio::select! {
                biased;
                () = self.shutdown.cancelled() => break,
                result = tick.next(|after, limit| async move {
                    state.scan_keys_by_kind_page_bounded(KeyKind::Retention, after.as_deref(), limit).await
                }) => result?,
            };
            let Some((canonical, raw)) = entry else {
                break;
            };
            let Some(key) = canonical_key(&canonical, KeyKind::Retention) else {
                progress.invalid = true;
                continue;
            };
            if key.id.starts_with("idx:") {
                continue;
            }
            let Ok(policy) = serde_json::from_str::<RetentionPolicy>(&raw) else {
                progress.invalid = true;
                warn!(
                    key = canonical,
                    "invalid retention policy; snapshot will not publish"
                );
                continue;
            };
            if !policy.enabled {
                continue;
            }
            let scope = format!("{}:{}", policy.namespace, policy.tenant);
            if progress
                .staged_sources
                .get(&scope)
                .is_some_and(|source| source != &key)
            {
                progress.invalid = true;
                warn!(%scope, "conflicting retention policies; snapshot will not publish");
            }
            progress.staged_sources.insert(scope.clone(), key);
            progress.staged.insert(scope, policy);
        }
        let counts = tick.stats();
        debug!(worker = "retention_policies", records = counts.records, examined = counts.examined,
            pages = counts.pages, backend_requests = counts.backend_requests,
            migration_pages = counts.migration_pages, complete = counts.traversal_complete,
            exhausted = ?counts.exhausted, cancelled = self.shutdown.is_cancelled(),
            elapsed_ms = started.elapsed().as_millis(), "retention policy scan turn");
        if counts.traversal_complete {
            if std::mem::take(&mut progress.invalid) {
                progress.staged.clear();
                progress.staged_sources.clear();
                self.metrics.increment_retention_errors();
                return Err(
                    StateError::Serialization("invalid retention policy snapshot".into()).into(),
                );
            }
            self.retention_policies = std::mem::take(&mut progress.staged);
            progress.sources = std::mem::take(&mut progress.staged_sources);
        }
        Ok(())
    }
}

struct RetentionContext<'a> {
    state: &'a dyn StateStore,
    clock: &'a dyn Clock,
    encryptor: Option<&'a PayloadEncryptor>,
    metrics: &'a GatewayMetrics,
    sources: &'a HashMap<String, StateKey>,
    shutdown: &'a CancellationToken,
}

enum Disposition {
    Deleted,
    Held,
    Kept,
}

impl RetentionContext<'_> {
    async fn reap(
        &self,
        kind: KeyKind,
        progress: &mut ScanProgress,
        budget: ScanBudget,
    ) -> Result<(), Error> {
        let started = tokio::time::Instant::now();
        let mut tick = progress.tick(budget)?;
        let mut deleted = 0;
        let mut skipped = 0;
        let mut errors = 0;
        loop {
            let entry = tokio::select! {
                biased;
                () = self.shutdown.cancelled() => break,
                result = tick.next(|after, limit| {
                    let kind = kind.clone();
                    async move { self.state.scan_keys_by_kind_page_bounded(kind, after.as_deref(), limit).await }
                }) => result?,
            };
            let Some((canonical, _)) = entry else {
                break;
            };
            match self.reap_record(&canonical, kind.clone()).await {
                Ok(Disposition::Deleted) => {
                    deleted += 1;
                    self.metrics.increment_retention_deleted_state();
                }
                Ok(Disposition::Held) => {
                    skipped += 1;
                    self.metrics.increment_retention_skipped_compliance();
                }
                Ok(Disposition::Kept) => {}
                Err(error) => {
                    errors += 1;
                    self.metrics.increment_retention_errors();
                    warn!(%canonical, %error, "retention record failed; other records continue");
                }
            }
        }
        let counts = tick.stats();
        debug!(worker = "retention_records", %kind, records = counts.records, examined = counts.examined,
            pages = counts.pages, backend_requests = counts.backend_requests,
            migration_pages = counts.migration_pages, complete = counts.traversal_complete,
            exhausted = ?counts.exhausted, cancelled = self.shutdown.is_cancelled(),
            deleted, skipped, errors, elapsed_ms = started.elapsed().as_millis(), "retention scan turn");
        Ok(())
    }

    async fn reap_record(&self, canonical: &str, kind: KeyKind) -> Result<Disposition, Error> {
        let Some(key) = canonical_key(canonical, kind.clone()) else {
            return Ok(Disposition::Kept);
        };
        let scope = format!("{}:{}", key.namespace, key.tenant);
        let Some(source) = self.sources.get(&scope) else {
            return Ok(Disposition::Kept);
        };
        let Some((raw_policy, policy_version)) = self.state.get_versioned(source).await? else {
            return Ok(Disposition::Kept);
        };
        let policy: RetentionPolicy = serde_json::from_str(&raw_policy)?;
        // A cached snapshot discovers scopes. Reload the policy before deciding
        // whether a row can be deleted, including while a new snapshot is staged.
        if !policy.enabled
            || policy.namespace != key.namespace.as_str()
            || policy.tenant != key.tenant.as_str()
        {
            return Ok(Disposition::Kept);
        }
        if policy.compliance_hold {
            return Ok(Disposition::Held);
        }
        let ttl = if kind == KeyKind::Chain {
            policy.state_ttl_seconds
        } else {
            policy.event_ttl_seconds
        };
        let Some(cutoff) = ttl
            .and_then(|seconds| i64::try_from(seconds).ok())
            .and_then(chrono::Duration::try_seconds)
            .and_then(|duration| self.clock.now().checked_sub_signed(duration))
        else {
            return Ok(Disposition::Kept);
        };
        let Some((raw, version)) = self.state.get_versioned(&key).await? else {
            return Ok(Disposition::Kept);
        };
        let value = match self.encryptor {
            Some(encryptor) => encryptor.decrypt_str(&raw)?,
            None => raw.clone(),
        };
        let record: serde_json::Value = serde_json::from_str(&value)?;
        let timestamp = if kind == KeyKind::Chain {
            // Receipt-owned executions must outlive operational recovery.
            if record
                .get("dispatch_receipt_id")
                .and_then(serde_json::Value::as_str)
                .is_some()
                || !matches!(
                    record.get("status").and_then(serde_json::Value::as_str),
                    Some("completed" | "failed" | "cancelled" | "timed_out")
                )
            {
                return Ok(Disposition::Kept);
            }
            record
                .get("started_at")
                .or_else(|| record.get("updated_at"))
        } else {
            if record.get("state").and_then(serde_json::Value::as_str) != Some("resolved") {
                return Ok(Disposition::Kept);
            }
            record.get("updated_at")
        };
        let Some(timestamp) = timestamp
            .and_then(serde_json::Value::as_str)
            .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
        else {
            return Ok(Disposition::Kept);
        };
        if timestamp >= cutoff {
            return Ok(Disposition::Kept);
        }
        let deleted = if kind == KeyKind::Chain {
            self.delete_chain(
                acteon_state::ObservedValue {
                    key: &key,
                    version,
                    value: &raw,
                },
                acteon_state::ObservedValue {
                    key: source,
                    version: policy_version,
                    value: &raw_policy,
                },
                &record,
                timestamp.with_timezone(&chrono::Utc),
            )
            .await?
        } else {
            self.state
                .compare_and_delete_value(&key, version, &raw)
                .await?
        };
        if deleted {
            return Ok(Disposition::Deleted);
        }
        Ok(Disposition::Kept)
    }
    async fn delete_chain(
        &self,
        target: acteon_state::ObservedValue<'_>,
        guard: acteon_state::ObservedValue<'_>,
        record: &serde_json::Value,
        timestamp: chrono::DateTime<chrono::Utc>,
    ) -> Result<bool, Error> {
        let native: Option<acteon_core::execution_history::HistoryRetention> = record
            .get("history_retention")
            .filter(|value| !value.is_null())
            .map(|value| serde_json::from_value(value.clone()))
            .transpose()?;
        let prepared = crate::execution::retention::prepare_policy_deletion(
            self.state,
            target.key,
            guard.key.clone(),
            timestamp,
            native.as_ref(),
            self.clock.now(),
        )
        .await?;
        let receipt_value = serde_json::to_string(&prepared.intent)?;
        let applied = self
            .state
            .delete_with_receipt(acteon_state::DeleteWithReceipt {
                target,
                guard,
                fence: Some(acteon_state::ObservedValue {
                    key: &prepared.counter_key,
                    version: prepared.counter_version,
                    value: &prepared.counter_value,
                }),
                receipt_key: &prepared.receipt_key,
                receipt_value: &receipt_value,
            })
            .await?;
        if applied
            && let Err(error) = self
                .state
                .index_timeout(
                    &prepared.receipt_key,
                    prepared.intent.expires_at.timestamp_millis(),
                )
                .await
        {
            warn!(%error, intent_id = %prepared.intent.intent_id, "policy history cleanup hint requires repair");
        }
        Ok(applied)
    }
}

fn canonical_key(canonical: &str, kind: KeyKind) -> Option<StateKey> {
    let mut parts = canonical.splitn(4, ':');
    let namespace = parts.next()?;
    let tenant = parts.next()?;
    if parts.next()? != kind.as_str() {
        return None;
    }
    Some(StateKey::new(namespace, tenant, kind, parts.next()?))
}
