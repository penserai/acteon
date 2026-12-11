//! Budgeted intent discovery and one durable history page per work turn.

use acteon_core::{ChainState, WorkflowExecution};
use acteon_state::{
    CasResult, DueIndex, KeyKind, StateKey,
    scan::{ScanBudget, ScanProgress},
};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use super::{HistoryRetentionIntent, INTENT_KIND, owner::RetentionOwner};
use crate::{Gateway, GatewayError, execution::EXEC_HISTORY_KIND};

#[derive(Default)]
pub(crate) struct HistoryCleanupProgress {
    due: ScanProgress,
    horizon: Option<i64>,
    selected: Option<StateKey>,
    audit: ScanProgress,
    audit_selected: Option<StateKey>,
}

impl HistoryCleanupProgress {
    /// Discovery and event processing alternate. This keeps nested scans from
    /// multiplying the configured budget; a large intent gets one page per turn.
    pub(crate) async fn tick(
        &mut self,
        gateway: &Gateway,
        budget: ScanBudget,
        stop: &CancellationToken,
    ) -> Result<(), GatewayError> {
        budget.validate()?;
        if stop.is_cancelled() {
            return Ok(());
        }
        if let Some(key) = self.selected.take() {
            return cleanup_page(gateway, &key, budget, stop).await;
        }
        let horizon = *self
            .horizon
            .get_or_insert_with(|| gateway.clock.now().timestamp_millis());
        let mut tick = self.due.tick(budget)?;
        loop {
            let row = tokio::select! {
                biased;
                () = stop.cancelled() => break,
                row = tick.next(|after, limit| async move {
                    gateway.state.scan_due_page_bounded(DueIndex::Timeout, horizon, after.as_deref(), limit).await
                }) => row?,
            };
            let Some((canonical, _)) = row else { break };
            if let Some(key) = canonical_key(&canonical, INTENT_KIND) {
                self.selected = Some(key);
                break;
            }
        }
        let counts = tick.stats();
        if counts.traversal_complete {
            self.horizon = None;
        }
        debug!(worker = "history_due", records = counts.records, examined = counts.examined,
            pages = counts.pages, backend_requests = counts.backend_requests, complete = counts.traversal_complete,
            exhausted = ?counts.exhausted, selected = self.selected.is_some(), "history cleanup discovery turn");
        Ok(())
    }

    /// Independent slow traversal restores hints from durable unfinished intents.
    pub(crate) async fn audit(
        &mut self,
        gateway: &Gateway,
        budget: ScanBudget,
        stop: &CancellationToken,
    ) -> Result<(), GatewayError> {
        budget.validate()?;
        if stop.is_cancelled() {
            return Ok(());
        }
        if let Some(key) = self.audit_selected.take() {
            return audit_history_page(gateway, &key, budget, stop).await;
        }
        let mut tick = self.audit.tick(budget)?;
        let mut first_error = None;
        let mut repaired = 0;
        loop {
            let row = tokio::select! {
                biased;
                () = stop.cancelled() => break,
                row = tick.next(|after, limit| async move {
                    gateway.state.scan_keys_by_kind_page_bounded(KeyKind::Custom(INTENT_KIND.into()), after.as_deref(), limit).await
                }) => row?,
            };
            let Some((canonical, _)) = row else { break };
            let Some(key) = canonical_key(&canonical, INTENT_KIND) else {
                continue;
            };
            match audit_candidate(gateway, &key).await {
                Ok(AuditAction::Restored) => repaired += 1,
                Ok(AuditAction::Inspect) => {
                    self.audit_selected = Some(key);
                    break;
                }
                Ok(AuditAction::Missing) => {}
                Err(error) => {
                    warn!(%canonical, %error, "history intent audit failed; other intents continue");
                    first_error.get_or_insert(error);
                }
            }
        }
        let counts = tick.stats();
        debug!(worker = "history_intent_audit", records = counts.records, examined = counts.examined,
            pages = counts.pages, backend_requests = counts.backend_requests, repaired,
            complete = counts.traversal_complete, exhausted = ?counts.exhausted, "history intent audit turn");
        first_error.map_or(Ok(()), Err)
    }
}

enum AuditAction {
    Restored,
    Inspect,
    Missing,
}

async fn audit_candidate(gateway: &Gateway, key: &StateKey) -> Result<AuditAction, GatewayError> {
    let Some((intent, _)) = load(gateway, key).await? else {
        return Ok(AuditAction::Missing);
    };
    if intent.completed {
        return Ok(AuditAction::Inspect);
    }
    index_pending(gateway, key, &intent).await?;
    Ok(AuditAction::Restored)
}

async fn audit_history_page(
    gateway: &Gateway,
    key: &StateKey,
    budget: ScanBudget,
    stop: &CancellationToken,
) -> Result<(), GatewayError> {
    let Some((mut intent, version)) = load(gateway, key).await? else {
        return Ok(());
    };
    if !intent.completed {
        index_pending(gateway, key, &intent).await?;
        return Ok(());
    }
    let mut candidate = intent.clone();
    candidate.completed = false;
    if !matches!(admission(gateway, &candidate).await?, Admission::Ready) {
        return Ok(());
    }
    let prefix = format!("{}:", intent.owner.id);
    let page = tokio::select! {
        biased;
        () = stop.cancelled() => return Ok(()),
        result = tokio::time::timeout(budget.max_duration, gateway.state.scan_keys_page_bounded(
            intent.owner.namespace.as_str(), intent.owner.tenant.as_str(), KeyKind::Custom(EXEC_HISTORY_KIND.into()),
            Some(&prefix), intent.audit_cursor.as_deref(), budget.page_size.min(budget.max_records))) => match result {
                Ok(page) => page?, Err(_) => return Ok(()),
            },
    };
    let pending: Vec<_> = page
        .entries
        .into_iter()
        .filter(|(key, raw)| {
            history_key(&intent, key).is_some_and(|(_, sequence)| {
                super::event::eligible_record(gateway, &intent, raw, sequence)
            })
        })
        .map(|(key, _)| key)
        .collect();
    let found = pending.len();
    if found > 0 {
        intent.pending = pending;
        intent.completed = false;
        intent.scan_finished = page.next_cursor.is_none();
        intent.cursor = page.next_cursor;
        intent.audit_cursor = None;
        intent.next_attempt_ms = Some(gateway.clock.now().timestamp_millis());
        if save(gateway, key, &intent, version).await? {
            restore_hint(gateway, key).await?;
        }
    } else if intent.audit_cursor != page.next_cursor {
        intent.audit_cursor = page.next_cursor;
        save(gateway, key, &intent, version).await?;
    }
    debug!(worker = "history_late_append_audit", examined = page.examined, backend_requests = page.backend_requests,
        found, intent_id = %intent.intent_id, "completed history intent audit page");
    Ok(())
}

fn canonical_key(canonical: &str, kind: &str) -> Option<StateKey> {
    let parts: Vec<_> = canonical.splitn(4, ':').collect();
    (parts.len() == 4 && parts[2] == kind)
        .then(|| StateKey::new(parts[0], parts[1], KeyKind::Custom(kind.into()), parts[3]))
}

pub(super) async fn load(
    gateway: &Gateway,
    key: &StateKey,
) -> Result<Option<(HistoryRetentionIntent, u64)>, GatewayError> {
    let Some((raw, version)) = gateway.state.get_versioned(key).await? else {
        return Ok(None);
    };
    let intent: HistoryRetentionIntent =
        serde_json::from_str(&raw).map_err(|error| GatewayError::ChainError(error.to_string()))?;
    if intent.intent_id != key.id
        || intent.owner.namespace != key.namespace
        || intent.owner.tenant != key.tenant
        || !(intent.owner.kind == KeyKind::Chain
            || intent.owner.kind == KeyKind::Custom(crate::workflow::WORKFLOW_EXEC_KIND.into()))
        || intent.pending.len() > 1000
    {
        return Err(GatewayError::ChainError(
            "invalid history cleanup intent identity".into(),
        ));
    }
    Ok(Some((intent, version)))
}

async fn restore_hint(gateway: &Gateway, key: &StateKey) -> Result<bool, GatewayError> {
    let Some((intent, _)) = load(gateway, key).await? else {
        return Ok(false);
    };
    if intent.completed {
        return Ok(false);
    }
    index_pending(gateway, key, &intent).await?;
    Ok(true)
}

async fn index_pending(
    gateway: &Gateway,
    key: &StateKey,
    intent: &HistoryRetentionIntent,
) -> Result<(), GatewayError> {
    gateway
        .state
        .index_timeout(
            key,
            intent
                .next_attempt_ms
                .unwrap_or(intent.expires_at.timestamp_millis()),
        )
        .await?;
    Ok(())
}

enum Admission {
    Ready,
    Defer,
    Retire,
}

async fn admission(
    gateway: &Gateway,
    intent: &HistoryRetentionIntent,
) -> Result<Admission, GatewayError> {
    if intent.completed {
        return Ok(Admission::Retire);
    }
    if intent.explicit {
        return Ok(if intent.expires_at <= gateway.clock.now() {
            Admission::Ready
        } else {
            Admission::Defer
        });
    }
    if let Some(policy) = &intent.policy
        && !policy.permits_cleanup(gateway, &intent.owner).await?
    {
        return Ok(Admission::Defer);
    }
    let Some(raw) = gateway.state.get(&intent.owner).await? else {
        return Ok(if intent.expires_at <= gateway.clock.now() {
            Admission::Ready
        } else {
            Admission::Defer
        });
    };
    let json = gateway.decrypt_state_value(&raw)?;
    if intent.owner.kind == KeyKind::Chain {
        let chain: ChainState = serde_json::from_str(&json)
            .map_err(|error| GatewayError::ChainError(error.to_string()))?;
        owner_admission(gateway, intent, &chain)
    } else {
        let workflow: WorkflowExecution = serde_json::from_str(&json)
            .map_err(|error| GatewayError::ChainError(error.to_string()))?;
        owner_admission(gateway, intent, &workflow)
    }
}

fn owner_admission<T: RetentionOwner>(
    gateway: &Gateway,
    intent: &HistoryRetentionIntent,
    owner: &T,
) -> Result<Admission, GatewayError> {
    if owner.key() != intent.owner {
        return Err(GatewayError::ChainError(
            "history cleanup owner scope mismatch".into(),
        ));
    }
    if !owner.can_expire()
        || owner
            .marker()
            .is_none_or(|marker| marker.intent_id != intent.intent_id)
    {
        return Ok(Admission::Retire);
    }
    let marker = owner.marker().expect("marker checked");
    if !marker.applied
        || marker.expires_at > gateway.clock.now()
        || marker.expires_at > intent.expires_at
        || marker
            .high_water
            .is_some_and(|bound| bound > intent.high_water)
    {
        return Ok(Admission::Defer);
    }
    Ok(if intent.expires_at <= gateway.clock.now() {
        Admission::Ready
    } else {
        Admission::Defer
    })
}

async fn save(
    gateway: &Gateway,
    key: &StateKey,
    intent: &HistoryRetentionIntent,
    version: u64,
) -> Result<bool, GatewayError> {
    let raw = serde_json::to_string(intent)
        .map_err(|error| GatewayError::ChainError(error.to_string()))?;
    Ok(gateway
        .state
        .compare_and_swap(key, version, &raw, None)
        .await?
        == CasResult::Ok)
}

async fn retire_hint(gateway: &Gateway, key: &StateKey) -> Result<(), GatewayError> {
    gateway.state.remove_timeout_index(key).await?;
    // Completion can race a new deadline/high-water extension of this intent.
    restore_hint(gateway, key).await?;
    Ok(())
}

async fn finish_turn(
    gateway: &Gateway,
    key: &StateKey,
    intent: &mut HistoryRetentionIntent,
    version: u64,
) -> Result<(), GatewayError> {
    intent.next_attempt_ms = Some(gateway.clock.now().timestamp_millis());
    if save(gateway, key, intent, version).await? {
        if intent.completed {
            retire_hint(gateway, key).await?;
        } else {
            restore_hint(gateway, key).await?;
        }
    }
    Ok(())
}

async fn cleanup_page(
    gateway: &Gateway,
    key: &StateKey,
    budget: ScanBudget,
    stop: &CancellationToken,
) -> Result<(), GatewayError> {
    let started = tokio::time::Instant::now();
    let deadline = started
        .checked_add(budget.max_duration)
        .ok_or_else(|| GatewayError::ChainError("history cleanup deadline overflow".into()))?;
    let Some((mut intent, mut version)) = load(gateway, key).await? else {
        return retire_hint(gateway, key).await;
    };
    match admission(gateway, &intent).await? {
        Admission::Retire => {
            intent.completed = true;
            intent.pending.clear();
            return finish_turn(gateway, key, &mut intent, version).await;
        }
        Admission::Defer => {
            let retry = gateway.clock.now().timestamp_millis().saturating_add(5000);
            intent.next_attempt_ms = Some(retry.max(intent.expires_at.timestamp_millis()));
            if save(gateway, key, &intent, version).await? {
                restore_hint(gateway, key).await?;
            }
            return Ok(());
        }
        Admission::Ready => {}
    }
    let mut examined = 0;
    let mut page_requests = 0;
    if intent.pending.is_empty() && !intent.scan_finished {
        let Some((page_examined, requests)) = scan_next_cleanup_page(
            gateway,
            key,
            &mut intent,
            &mut version,
            budget,
            deadline,
            stop,
        )
        .await?
        else {
            return Ok(());
        };
        examined = page_examined;
        page_requests = requests;
    }
    let pending = std::mem::take(&mut intent.pending);
    let mut attempted = 0;
    let mut deleted = 0;
    let mut error = None;
    let mut pending = pending.into_iter();
    while let Some(canonical) = pending.next() {
        if stop.is_cancelled()
            || tokio::time::Instant::now() >= deadline
            || attempted >= budget.max_records
        {
            intent.pending.push(canonical);
            intent.pending.extend(pending);
            break;
        }
        // Both intent revision and owner are fresh for each admitted deletion.
        let Some((_, current_version)) = load(gateway, key).await? else {
            return Ok(());
        };
        if current_version != version {
            return Ok(());
        }
        match admission(gateway, &intent).await? {
            Admission::Retire => {
                intent.completed = true;
                break;
            }
            Admission::Defer => {
                intent.pending.push(canonical);
                intent.pending.extend(pending);
                break;
            }
            Admission::Ready => {}
        }
        attempted += 1;
        match delete_event(gateway, &intent, &canonical).await {
            Ok(Some(true)) => deleted += 1,
            Ok(Some(false)) => {}
            Ok(None) => intent.pending.push(canonical),
            Err(failure) => {
                intent.pending.push(canonical);
                error.get_or_insert(failure);
            }
        }
    }
    intent.completed |= intent.scan_finished && intent.pending.is_empty();
    if intent.completed {
        intent.pending.clear();
    }
    finish_turn(gateway, key, &mut intent, version).await?;
    debug!(worker = "history_cleanup", intent_id = %intent.intent_id, examined, page_requests, attempted, deleted,
        pending = intent.pending.len(), complete = intent.completed, cancelled = stop.is_cancelled(),
        elapsed_ms = started.elapsed().as_millis(), "history cleanup work turn");
    error.map_or(Ok(()), Err)
}

async fn scan_next_cleanup_page(
    gateway: &Gateway,
    key: &StateKey,
    intent: &mut HistoryRetentionIntent,
    version: &mut u64,
    budget: ScanBudget,
    deadline: tokio::time::Instant,
    stop: &CancellationToken,
) -> Result<Option<(usize, usize)>, GatewayError> {
    let prefix = format!("{}:", intent.owner.id);
    let page = tokio::select! {
        biased;
        () = stop.cancelled() => return Ok(None),
        result = tokio::time::timeout_at(deadline, gateway.state.scan_keys_page_bounded(
            intent.owner.namespace.as_str(), intent.owner.tenant.as_str(), KeyKind::Custom(EXEC_HISTORY_KIND.into()),
            Some(&prefix), intent.cursor.as_deref(), budget.page_size.min(budget.max_records))) => match result {
                Ok(page) => page?, Err(_) => return Ok(None),
            },
    };
    let examined = page.examined;
    let page_requests = page.backend_requests;
    intent.pending = page.entries.into_iter().map(|(key, _)| key).collect();
    intent.scan_finished = page.next_cursor.is_none();
    intent.cursor = page.next_cursor;
    // Publish the page before effects. A crash can replay deletes, never skip
    // an unprocessed remainder hidden behind an opaque backend cursor.
    if !save(gateway, key, intent, *version).await? {
        return Ok(None);
    }
    *version += 1;
    Ok(Some((examined, page_requests)))
}

async fn delete_event(
    gateway: &Gateway,
    intent: &HistoryRetentionIntent,
    canonical: &str,
) -> Result<Option<bool>, GatewayError> {
    let Some((key, sequence)) = history_key(intent, canonical) else {
        return Ok(Some(false));
    };
    let Some((raw, version)) = gateway.state.get_versioned(&key).await? else {
        return Ok(Some(false));
    };
    if !super::event::eligible_record(gateway, intent, &raw, sequence) {
        return Ok(Some(false));
    }
    Ok(gateway
        .state
        .compare_and_delete_value(&key, version, &raw)
        .await?
        .then_some(true))
}

fn history_key(intent: &HistoryRetentionIntent, canonical: &str) -> Option<(StateKey, u64)> {
    let key = canonical_key(canonical, EXEC_HISTORY_KIND)?;
    let prefix = format!("{}:", intent.owner.id);
    if key.namespace != intent.owner.namespace || key.tenant != intent.owner.tenant {
        return None;
    }
    let sequence = key.id.strip_prefix(&prefix)?.parse::<u64>().ok()?;
    Some((key, sequence))
}
