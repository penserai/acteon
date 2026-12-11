use acteon_state::{
    KeyKind,
    repair::RepairScope,
    scan::{ScanBudget, ScanProgress, ScanStats},
};
use tokio_util::sync::CancellationToken;

use super::super::BackgroundProcessor;
use crate::{Gateway, GatewayError, execution::recovery::CHAIN_REPAIR_QUEUE};

impl BackgroundProcessor {
    /// Rotate through scope hints, retaining each scope's opaque pending cursor.
    /// The work budget is shared across scopes; metadata has its own bounded scan.
    pub(crate) async fn process_chain_repair_tickets(&mut self) -> Result<(), GatewayError> {
        let Some(gateway) = self.gateway.clone() else {
            return Ok(());
        };
        let budget = self.config.recovery_budget;
        let started = tokio::time::Instant::now();
        let deadline = started
            .checked_add(budget.max_duration)
            .ok_or_else(|| acteon_state::StateError::Backend("repair deadline overflows".into()))?;
        let mut catalog = self.chain_recovery.work_scopes.tick(ScanBudget {
            max_records: budget.max_pages,
            page_size: budget.page_size.min(budget.max_pages),
            ..budget
        })?;
        let mut records_left = budget.max_records;
        let mut pages_left = budget.max_pages;
        let mut scopes = 0;
        let mut attempted = 0;
        let mut acknowledged = 0;
        let mut max_lag_ms = 0i64;
        let mut first_error = None;
        while records_left > 0 && pages_left > 0 && scopes < budget.max_pages {
            let duration = deadline.saturating_duration_since(tokio::time::Instant::now());
            if duration.is_zero() || self.shutdown.is_cancelled() {
                break;
            }
            let entry = tokio::select! {
                biased;
                () = self.shutdown.cancelled() => break,
                result = catalog.next(|after, limit| {
                    let gateway = &gateway;
                    async move { CHAIN_REPAIR_QUEUE.scopes_page(gateway.state.as_ref(), after.as_deref(), limit).await }
                }) => result?,
            };
            let Some((key, raw)) = entry else {
                break;
            };
            scopes += 1;
            let scope = match CHAIN_REPAIR_QUEUE.decode_scope(&key, &raw) {
                Ok(scope) => scope,
                Err(error) => {
                    first_error.get_or_insert(error.into());
                    continue;
                }
            };
            let duration = deadline.saturating_duration_since(tokio::time::Instant::now());
            if duration.is_zero() {
                break;
            }
            let turn = run_repair_scope_turn(
                &gateway,
                &scope,
                &mut self.chain_recovery.work_by_scope,
                ScanBudget {
                    // One page is one tenant quantum. The catalog cursor then
                    // advances before any scope can consume another quantum,
                    // so a large backlog cannot monopolize the whole turn.
                    max_records: records_left.min(budget.page_size),
                    max_pages: 1,
                    page_size: budget.page_size,
                    max_duration: duration,
                },
                deadline,
                &self.shutdown,
            )
            .await?;
            attempted += turn.counts.records;
            acknowledged += turn.acknowledged;
            max_lag_ms = max_lag_ms.max(turn.max_lag_ms);
            if let Some(error) = turn.error {
                first_error.get_or_insert(error);
            }
            records_left =
                records_left.saturating_sub(turn.counts.records.max(turn.counts.examined));
            pages_left = pages_left.saturating_sub(turn.counts.pages);
        }
        log_turn(
            scopes,
            attempted,
            acknowledged,
            max_lag_ms,
            catalog.stats(),
            started.elapsed(),
            self.shutdown.is_cancelled(),
        );
        first_error.map_or(Ok(()), Err)
    }

    pub(crate) async fn audit_chain_repair_tickets(&mut self) -> Result<(), GatewayError> {
        let Some(gateway) = &self.gateway else {
            return Ok(());
        };
        audit_tickets(
            gateway,
            &mut self.chain_recovery.ticket_audit,
            self.config.recovery_budget,
            &self.shutdown,
        )
        .await
    }
}

struct ScopeTurn {
    counts: ScanStats,
    acknowledged: usize,
    max_lag_ms: i64,
    error: Option<GatewayError>,
}

async fn run_repair_scope_turn(
    gateway: &Gateway,
    scope: &RepairScope,
    work_by_scope: &mut std::collections::BTreeMap<RepairScope, ScanProgress>,
    budget: ScanBudget,
    deadline: tokio::time::Instant,
    stop: &CancellationToken,
) -> Result<ScopeTurn, GatewayError> {
    let progress = work_by_scope.entry(scope.clone()).or_default();
    let mut turn = process_scope(gateway, scope, progress, budget, stop).await?;
    let counts = turn.counts;
    tracing::debug!(
        worker = "chain_pending_repair",
        namespace = %scope.namespace,
        tenant = %scope.tenant,
        records = counts.records,
        examined = counts.examined,
        pages = counts.pages,
        backend_requests = counts.backend_requests,
        exhausted = ?counts.exhausted,
        complete = counts.traversal_complete,
        backlog_remaining = !counts.traversal_complete,
        max_lag_ms = turn.max_lag_ms,
        "pending repair scope turn"
    );
    if counts.traversal_complete
        && !stop.is_cancelled()
        && tokio::time::Instant::now() < deadline
        && let Err(error) = retire_scope(gateway, scope, work_by_scope).await
    {
        turn.error.get_or_insert(error);
    }
    Ok(turn)
}

async fn retire_scope(
    gateway: &Gateway,
    scope: &RepairScope,
    progress: &mut std::collections::BTreeMap<RepairScope, ScanProgress>,
) -> Result<(), GatewayError> {
    if CHAIN_REPAIR_QUEUE
        .retire_empty_scope(gateway.state.as_ref(), scope)
        .await?
    {
        progress.remove(scope);
    }
    Ok(())
}

async fn process_scope(
    gateway: &Gateway,
    scope: &RepairScope,
    progress: &mut ScanProgress,
    budget: ScanBudget,
    stop: &CancellationToken,
) -> Result<ScopeTurn, GatewayError> {
    let mut tick = progress.tick(budget)?;
    let mut acknowledged = 0;
    let mut max_lag_ms = 0i64;
    let mut error = None;
    loop {
        let entry = tokio::select! {
            biased;
            () = stop.cancelled() => break,
            result = tick.next(|after, limit| async move {
                CHAIN_REPAIR_QUEUE.pending_page(gateway.state.as_ref(), scope, after.as_deref(), limit).await
            }) => match result {
                Ok(row) => row,
                Err(failure) => { error.get_or_insert(failure.into()); break; }
            },
        };
        let Some((key, _)) = entry else {
            break;
        };
        match process_ticket(gateway, scope, &key).await {
            Ok((done, lag_ms)) => {
                acknowledged += usize::from(done);
                max_lag_ms = max_lag_ms.max(lag_ms);
            }
            Err(failure) => {
                error.get_or_insert(failure);
            }
        }
    }
    Ok(ScopeTurn {
        counts: tick.stats(),
        acknowledged,
        max_lag_ms,
        error,
    })
}

async fn process_ticket(
    gateway: &Gateway,
    scope: &RepairScope,
    key: &str,
) -> Result<(bool, i64), GatewayError> {
    let Some(pending) = CHAIN_REPAIR_QUEUE
        .load(gateway.state.as_ref(), scope, key)
        .await?
    else {
        return Ok((false, 0));
    };
    if pending.ticket.record.kind != KeyKind::Chain {
        return Err(GatewayError::ChainError(
            "chain repair ticket kind mismatch".into(),
        ));
    }
    let result = Box::pin(gateway.repair_chain_record(&pending.ticket.record.canonical())).await?;
    if !result.complete {
        return Ok((false, 0));
    }
    let lag_ms = gateway
        .clock
        .now()
        .timestamp_millis()
        .saturating_sub(pending.ticket.created_at_ms);
    let acknowledged = CHAIN_REPAIR_QUEUE
        .acknowledge(gateway.state.as_ref(), &pending)
        .await
        .map_err(GatewayError::from)?;
    Ok((acknowledged, lag_ms))
}

async fn audit_tickets(
    gateway: &Gateway,
    progress: &mut ScanProgress,
    budget: ScanBudget,
    stop: &CancellationToken,
) -> Result<(), GatewayError> {
    let mut tick = progress.tick(budget)?;
    let mut first_error = None;
    loop {
        let entry = tokio::select! {
            biased;
            () = stop.cancelled() => break,
            result = tick.next(|after, limit| async move {
                CHAIN_REPAIR_QUEUE.audit_page(gateway.state.as_ref(), after.as_deref(), limit).await
            }) => result?,
        };
        let Some((key, raw)) = entry else {
            break;
        };
        if let Err(error) = CHAIN_REPAIR_QUEUE
            .restore_ticket_scope(gateway.state.as_ref(), &key, &raw)
            .await
        {
            first_error.get_or_insert(error.into());
        }
    }
    let counts = tick.stats();
    tracing::debug!(worker = "chain_ticket_audit", examined = counts.examined, pages = counts.pages,
        backend_requests = counts.backend_requests, exhausted = ?counts.exhausted,
        complete = counts.traversal_complete, "repair ticket audit turn");
    first_error.map_or(Ok(()), Err)
}

fn log_turn(
    scopes: usize,
    attempted: usize,
    acknowledged: usize,
    max_lag_ms: i64,
    counts: ScanStats,
    elapsed: std::time::Duration,
    cancelled: bool,
) {
    tracing::debug!(
        worker = "chain_pending_repair",
        scopes,
        attempted,
        acknowledged,
        max_lag_ms,
        catalog_examined = counts.examined,
        catalog_pages = counts.pages,
        catalog_requests = counts.backend_requests,
        elapsed_ms = elapsed.as_millis(),
        cancelled,
        backlog_remaining = !counts.traversal_complete,
        "pending chain repair turn"
    );
}
