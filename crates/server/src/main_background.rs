use std::sync::Arc;
use std::time::Duration;

use acteon_core::{Action, StreamEvent, StreamEventType};
use acteon_gateway::background::{RecurringActionDueEvent, ScheduledActionDueEvent};
use acteon_gateway::{
    ApprovalRetryEvent, BackgroundConfig, BackgroundProcessorBuilder, ChainAdvanceEvent, Gateway,
    GroupFlushEvent, GroupManager, TimeoutEvent,
};
use acteon_server::config::ActeonConfig;
use acteon_state::StateStore;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tracing::info;

pub(crate) type BackgroundHandle = (mpsc::Sender<()>, tokio::task::JoinHandle<()>);

/// Build and spawn the background processor and all event consumer tasks
/// when `[background].enabled = true`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_background_processor(
    config: &ActeonConfig,
    gateway: &Arc<Gateway>,
    group_manager: &Arc<GroupManager>,
    store: &Arc<dyn StateStore>,
    bg_stream_tx: tokio::sync::broadcast::Sender<StreamEvent>,
    payload_encryptor: Option<&Arc<acteon_crypto::PayloadEncryptor>>,
    background_consumers: &mut JoinSet<()>,
) -> Result<Option<BackgroundHandle>, Box<dyn std::error::Error>> {
    if !config.background.enabled {
        return Ok(None);
    }

    let bg_config = build_background_config(config);

    // Create channels for receiving flush, timeout, approval retry, chain advance,
    // scheduled, and recurring events.
    let (flush_tx, flush_rx) = mpsc::channel(100);
    let (timeout_tx, timeout_rx) = mpsc::channel(100);
    let (approval_retry_tx, approval_retry_rx) = mpsc::channel(100);
    let (chain_advance_tx, chain_advance_rx) = mpsc::channel(100);
    let (scheduled_action_tx, scheduled_action_rx) = mpsc::channel(100);
    let (recurring_action_tx, recurring_action_rx) = mpsc::channel(100);

    let mut bg_builder = BackgroundProcessorBuilder::new()
        .clock(gateway.as_ref().clock())
        .gateway(Arc::clone(gateway))
        .config(bg_config)
        .metrics(gateway.as_ref().metrics_arc())
        .group_manager(Arc::clone(group_manager))
        .state(Arc::clone(store))
        .group_flush_channel(flush_tx)
        .timeout_channel(timeout_tx)
        .stream_tx(bg_stream_tx);

    if config.background.enable_approval_retry {
        bg_builder = bg_builder.approval_retry_channel(approval_retry_tx);
    }
    if !config.chains.definitions.is_empty() {
        bg_builder = bg_builder.chain_advance_channel(chain_advance_tx);
    }
    if config.background.enable_scheduled_actions {
        bg_builder = bg_builder.scheduled_action_channel(scheduled_action_tx);
    }
    if config.background.enable_recurring_actions {
        bg_builder = bg_builder.recurring_action_channel(recurring_action_tx);
    }
    if let Some(enc) = payload_encryptor {
        bg_builder = bg_builder.payload_encryptor(Arc::clone(enc));
    }
    // Give the stale-task reaper the gateway's compliance-decorated
    // audit store so reaped A2A tasks land on the same hash chain
    // as action records.
    if let Some(audit) = gateway.as_ref().audit_store() {
        bg_builder = bg_builder.audit(audit);
    }

    let (mut processor, shutdown_tx) = bg_builder
        .build()
        .map_err(|e| format!("failed to build background processor: {e}"))?;

    let processor_handle = tokio::spawn(async move {
        processor.run().await;
    });

    spawn_group_flush_consumer(Arc::clone(gateway), flush_rx, background_consumers);
    spawn_timeout_consumer(
        Arc::clone(gateway),
        config.background.namespace.clone(),
        config.background.tenant.clone(),
        timeout_rx,
        background_consumers,
    );
    spawn_approval_retry_consumer(Arc::clone(gateway), approval_retry_rx, background_consumers);
    spawn_chain_advance_consumer(
        Arc::clone(gateway),
        config.chains.max_concurrent_advances,
        chain_advance_rx,
        background_consumers,
    );
    spawn_scheduled_action_consumer(
        Arc::clone(gateway),
        scheduled_action_rx,
        background_consumers,
    );
    spawn_recurring_action_consumer(
        Arc::clone(gateway),
        Arc::clone(store),
        recurring_action_rx,
        background_consumers,
    );

    info!("background processor started");
    Ok(Some((shutdown_tx, processor_handle)))
}

fn build_background_config(config: &ActeonConfig) -> BackgroundConfig {
    BackgroundConfig {
        recovery_budget: config.background.recovery.budget(),
        repair_interval: Duration::from_millis(config.background.recovery.interval_ms),
        group_flush_interval: Duration::from_secs(config.background.group_flush_interval_seconds),
        timeout_check_interval: Duration::from_secs(
            config.background.timeout_check_interval_seconds,
        ),
        cleanup_interval: Duration::from_secs(config.background.cleanup_interval_seconds),
        enable_group_flush: config.background.enable_group_flush,
        enable_timeout_processing: config.background.enable_timeout_processing,
        enable_approval_retry: config.background.enable_approval_retry,
        enable_chain_advancement: !config.chains.definitions.is_empty(),
        chain_check_interval: Duration::from_secs(5),
        enable_scheduled_actions: config.background.enable_scheduled_actions,
        scheduled_check_interval: Duration::from_secs(
            config.background.scheduled_check_interval_seconds,
        ),
        enable_recurring_actions: config.background.enable_recurring_actions,
        recurring_check_interval: Duration::from_secs(
            config.background.recurring_check_interval_seconds,
        ),
        enable_retention_reaper: config.background.enable_retention_reaper,
        retention_check_interval: Duration::from_secs(
            config.background.retention_check_interval_seconds,
        ),
        enable_stale_task_reaper: config.background.enable_stale_task_reaper,
        stale_task_check_interval: Duration::from_secs(
            config.background.stale_task_check_interval_seconds,
        ),
        enable_template_sync: config.background.enable_template_sync,
        template_sync_interval: Duration::from_secs(
            config.background.template_sync_interval_seconds,
        ),
        enable_silence_sync: config.background.enable_silence_sync,
        silence_sync_interval: Duration::from_secs(config.background.silence_sync_interval_seconds),
        enable_time_interval_sync: config.background.enable_time_interval_sync,
        time_interval_sync_interval: Duration::from_secs(
            config.background.time_interval_sync_interval_seconds,
        ),
        enable_group_sync: config.background.enable_group_sync,
        group_sync_interval: Duration::from_secs(config.background.group_sync_interval_seconds),
        namespace: config.background.namespace.clone(),
        tenant: config.background.tenant.clone(),
    }
}

fn spawn_group_flush_consumer(
    flush_gateway: Arc<Gateway>,
    mut flush_rx: mpsc::Receiver<GroupFlushEvent>,
    background_consumers: &mut JoinSet<()>,
) {
    background_consumers.spawn(async move {
        while let Some(event) = flush_rx.recv().await {
            let group = &event.group;

            // Restore trace context from the first event in the group.
            acteon_server::api::trace_context::restore_trace_context(&group.trace_context);

            info!(
                group_id = %group.group_id,
                event_count = group.size(),
                flushed_at = %event.flushed_at,
                "group flushed - dispatching notification"
            );

            let payloads: Vec<_> = group.events.iter().map(|e| e.payload.clone()).collect();
            let summary_payload = serde_json::json!({
                "group_id": group.group_id,
                "group_key": group.group_key,
                "event_count": group.size(),
                "events": payloads,
                "labels": group.labels,
                "flushed_at": event.flushed_at.to_rfc3339(),
            });

            let namespace = group
                .labels
                .get("namespace")
                .cloned()
                .unwrap_or_else(|| "default".to_string());
            let tenant = group
                .labels
                .get("tenant")
                .cloned()
                .unwrap_or_else(|| "default".to_string());
            let provider = group
                .labels
                .get("provider")
                .cloned()
                .unwrap_or_else(|| "webhook".to_string());

            let gw = flush_gateway.as_ref();
            let _ = gw.stream_tx().send(StreamEvent {
                id: uuid::Uuid::now_v7().to_string(),
                timestamp: chrono::Utc::now(),
                event_type: StreamEventType::GroupFlushed {
                    group_id: group.group_id.clone(),
                    event_count: group.size(),
                },
                namespace: namespace.clone(),
                tenant: tenant.clone(),
                action_type: None,
                action_id: None,
            });
            let _ = gw.stream_tx().send(StreamEvent {
                id: uuid::Uuid::now_v7().to_string(),
                timestamp: chrono::Utc::now(),
                event_type: StreamEventType::GroupResolved {
                    group_id: group.group_id.clone(),
                    group_key: group.group_key.clone(),
                },
                namespace: namespace.clone(),
                tenant: tenant.clone(),
                action_type: None,
                action_id: None,
            });

            let mut action = Action::new(
                namespace.as_str(),
                tenant.as_str(),
                provider.as_str(),
                "group_notification",
                summary_payload,
            );
            gw.sign_server_action(&mut action);

            match gw.dispatch_precounted_action(action).await {
                Ok(outcome) => {
                    info!(
                        group_id = %group.group_id,
                        ?outcome,
                        "group notification dispatched"
                    );
                }
                Err(e) => {
                    tracing::error!(
                        group_id = %group.group_id,
                        error = %e,
                        "failed to dispatch group notification"
                    );
                }
            }
        }
    });
}

fn spawn_timeout_consumer(
    timeout_gateway: Arc<Gateway>,
    timeout_namespace: String,
    timeout_tenant: String,
    mut timeout_rx: mpsc::Receiver<TimeoutEvent>,
    background_consumers: &mut JoinSet<()>,
) {
    background_consumers.spawn(async move {
        while let Some(event) = timeout_rx.recv().await {
            acteon_server::api::trace_context::restore_trace_context(&event.trace_context);

            info!(
                fingerprint = %event.fingerprint,
                state_machine = %event.state_machine,
                previous_state = %event.previous_state,
                new_state = %event.new_state,
                fired_at = %event.fired_at,
                "timeout fired - dispatching notification"
            );

            let gw = timeout_gateway.as_ref();
            let _ = gw.stream_tx().send(StreamEvent {
                id: uuid::Uuid::now_v7().to_string(),
                timestamp: chrono::Utc::now(),
                event_type: StreamEventType::Timeout {
                    fingerprint: event.fingerprint.clone(),
                    state_machine: event.state_machine.clone(),
                    previous_state: event.previous_state.clone(),
                    new_state: event.new_state.clone(),
                },
                namespace: timeout_namespace.clone(),
                tenant: timeout_tenant.clone(),
                action_type: None,
                action_id: None,
            });

            let timeout_payload = serde_json::json!({
                "fingerprint": event.fingerprint,
                "state_machine": event.state_machine,
                "previous_state": event.previous_state,
                "new_state": event.new_state,
                "fired_at": event.fired_at.to_rfc3339(),
            });

            let action = Action::new(
                timeout_namespace.as_str(),
                timeout_tenant.as_str(),
                "webhook",
                "timeout_notification",
                timeout_payload,
            );

            match gw.dispatch(action, None).await {
                Ok(outcome) => {
                    info!(
                        fingerprint = %event.fingerprint,
                        ?outcome,
                        "timeout notification dispatched"
                    );
                }
                Err(e) => {
                    tracing::error!(
                        fingerprint = %event.fingerprint,
                        error = %e,
                        "failed to dispatch timeout notification"
                    );
                }
            }
        }
    });
}

fn spawn_approval_retry_consumer(
    retry_gateway: Arc<Gateway>,
    mut approval_retry_rx: mpsc::Receiver<ApprovalRetryEvent>,
    background_consumers: &mut JoinSet<()>,
) {
    background_consumers.spawn(async move {
        while let Some(event) = approval_retry_rx.recv().await {
            info!(
                approval_id = %event.approval_id,
                namespace = %event.namespace,
                tenant = %event.tenant,
                "retrying approval notification"
            );

            let gw = retry_gateway.as_ref();
            match gw
                .retry_approval_notification(&event.namespace, &event.tenant, &event.approval_id)
                .await
            {
                Ok(true) => {
                    info!(
                        approval_id = %event.approval_id,
                        "approval notification retry succeeded"
                    );
                }
                Ok(false) => {
                    tracing::debug!(
                        approval_id = %event.approval_id,
                        "approval notification retry skipped (no longer eligible)"
                    );
                }
                Err(e) => {
                    tracing::error!(
                        approval_id = %event.approval_id,
                        error = %e,
                        "approval notification retry failed"
                    );
                }
            }
        }
    });
}

fn spawn_chain_advance_consumer(
    chain_gateway: Arc<Gateway>,
    max_concurrent: usize,
    mut chain_advance_rx: mpsc::Receiver<ChainAdvanceEvent>,
    background_consumers: &mut JoinSet<()>,
) {
    background_consumers.spawn(async move {
        let semaphore = Arc::new(tokio::sync::Semaphore::new(max_concurrent));
        let mut advances = JoinSet::new();
        while let Some(event) = chain_advance_rx.recv().await {
            while advances.try_join_next().is_some() {}
            let Ok(permit) = Arc::clone(&semaphore).acquire_owned().await else {
                break; // semaphore closed
            };
            let gw = Arc::clone(&chain_gateway);
            advances.spawn(async move {
                let _permit = permit;

                let trace_context = {
                    let gw = gw.as_ref();
                    gw.get_chain_status(&event.namespace, &event.tenant, &event.chain_id)
                        .await
                        .ok()
                        .flatten()
                        .map(|s| s.origin_action.trace_context)
                };

                if let Some(ctx) = trace_context {
                    acteon_server::api::trace_context::restore_trace_context(&ctx);
                }

                info!(
                    chain_id = %event.chain_id,
                    namespace = %event.namespace,
                    tenant = %event.tenant,
                    "advancing chain"
                );

                let gw = gw.as_ref();
                let _ = gw.stream_tx().send(StreamEvent {
                    id: uuid::Uuid::now_v7().to_string(),
                    timestamp: chrono::Utc::now(),
                    event_type: StreamEventType::ChainAdvanced {
                        chain_id: event.chain_id.clone(),
                    },
                    namespace: event.namespace.clone(),
                    tenant: event.tenant.clone(),
                    action_type: None,
                    action_id: None,
                });

                if let Err(e) =
                    Box::pin(gw.advance_chain(&event.namespace, &event.tenant, &event.chain_id))
                        .await
                {
                    tracing::error!(
                        chain_id = %event.chain_id,
                        error = %e,
                        "chain advancement failed"
                    );
                }
            });
        }
        while advances.join_next().await.is_some() {}
    });
}

fn spawn_scheduled_action_consumer(
    scheduled_gateway: Arc<Gateway>,
    mut scheduled_action_rx: mpsc::Receiver<ScheduledActionDueEvent>,
    background_consumers: &mut JoinSet<()>,
) {
    background_consumers.spawn(async move {
        while let Some(event) = scheduled_action_rx.recv().await {
            let gw = scheduled_gateway.as_ref();
            match gw.dispatch_scheduled_action(&event).await {
                Ok(Some(outcome)) => {
                    info!(action_id = %event.action_id, ?outcome, "scheduled action dispatched");
                }
                Ok(None) => {
                    tracing::debug!(action_id = %event.action_id, "stale or already consumed scheduled delivery");
                }
                Err(error) => {
                    tracing::error!(action_id = %event.action_id, %error, "scheduled dispatch failed; delivery remains recoverable");
                }
            }
        }
    });
}

fn spawn_recurring_action_consumer(
    recurring_gateway: Arc<Gateway>,
    recurring_store: Arc<dyn StateStore>,
    mut recurring_action_rx: mpsc::Receiver<RecurringActionDueEvent>,
    background_consumers: &mut JoinSet<()>,
) {
    background_consumers.spawn(async move {
        while let Some(event) = recurring_action_rx.recv().await {
            let recurring = &event.recurring_action;
            info!(
                recurring_id = %event.recurring_id,
                namespace = %event.namespace,
                tenant = %event.tenant,
                cron_expr = %recurring.cron_expr,
                "processing recurring action"
            );

            let mut action = Action::new(
                event.namespace.as_str(),
                event.tenant.as_str(),
                recurring.action_template.provider.as_str(),
                recurring.action_template.action_type.as_str(),
                recurring.action_template.payload.clone(),
            );

            let gw = recurring_gateway.as_ref();
            let now = chrono::Utc::now();
            action.dedup_key = recurring
                .action_template
                .resolve_dedup_key(&event.recurring_id, &now);

            if let acteon_gateway::OverlapDecision::Skip { .. } = gw
                .enforce_overlap_policy(
                    event.namespace.as_str(),
                    event.tenant.as_str(),
                    &event.recurring_id,
                    recurring,
                )
                .await
            {
                record_skipped_recurring_state(gw, recurring_store.as_ref(), &event, now).await;
                continue;
            }

            gw.sign_server_action(&mut action);

            match gw.dispatch_precounted_action(action).await {
                Ok(outcome) => {
                    info!(
                        recurring_id = %event.recurring_id,
                        ?outcome,
                        "recurring action dispatched"
                    );
                    gw.metrics().increment_recurring_dispatched();
                    record_dispatched_recurring_state(
                        gw,
                        recurring_store.as_ref(),
                        &event,
                        &outcome,
                        now,
                    )
                    .await;
                }
                Err(e) => {
                    tracing::error!(
                        recurring_id = %event.recurring_id,
                        error = %e,
                        "failed to dispatch recurring action"
                    );
                    gw.metrics().increment_recurring_errors();
                }
            }
        }
    });
}

async fn record_skipped_recurring_state(
    gw: &Gateway,
    store: &dyn StateStore,
    event: &RecurringActionDueEvent,
    now: chrono::DateTime<chrono::Utc>,
) {
    let rec_key = acteon_state::StateKey::new(
        event.namespace.as_str(),
        event.tenant.as_str(),
        acteon_state::KeyKind::RecurringAction,
        &event.recurring_id,
    );
    if let Ok(Some((obs_val, obs_ver))) = store.get_versioned(&rec_key).await
        && let Ok(data_str) = gw.decrypt_state_value(&obs_val)
        && let Ok(mut rec) = serde_json::from_str::<acteon_core::RecurringAction>(&data_str)
    {
        rec.updated_at = now;
        rec.next_execution_at = acteon_core::validate_cron_expr(&rec.cron_expr)
            .ok()
            .and_then(|cron| {
                acteon_core::validate_timezone(&rec.timezone)
                    .ok()
                    .and_then(|tz| acteon_core::next_occurrence(&cron, tz, &now))
            });
        if let Ok(json) = serde_json::to_string(&rec) {
            match gw.encrypt_state_value(&json) {
                Ok(encrypted) => {
                    if let Err(e) = acteon_state::update_recurring_if_present(
                        store, &rec_key, obs_ver, &obs_val, &encrypted,
                    )
                    .await
                    {
                        tracing::warn!(
                            recurring_id = %event.recurring_id,
                            error = %e,
                            "failed to persist skipped recurring action state"
                        );
                    }
                }
                Err(e) => {
                    tracing::error!(
                        recurring_id = %event.recurring_id,
                        error = %e,
                        "refusing to persist plaintext recurring action after encryption failure"
                    );
                }
            }
        }
    }
}

async fn record_dispatched_recurring_state(
    gw: &Gateway,
    store: &dyn StateStore,
    event: &RecurringActionDueEvent,
    outcome: &acteon_core::ActionOutcome,
    now: chrono::DateTime<chrono::Utc>,
) {
    let rec_key = acteon_state::StateKey::new(
        event.namespace.as_str(),
        event.tenant.as_str(),
        acteon_state::KeyKind::RecurringAction,
        &event.recurring_id,
    );
    let Ok(Some((obs_val, obs_ver))) = store.get_versioned(&rec_key).await else {
        return;
    };
    let Ok(data_str) = gw.decrypt_state_value(&obs_val) else {
        return;
    };
    let Ok(mut rec) = serde_json::from_str::<acteon_core::RecurringAction>(&data_str) else {
        return;
    };

    rec.last_executed_at = Some(now);
    rec.execution_count += 1;
    rec.updated_at = now;
    if let acteon_core::ActionOutcome::ChainStarted { chain_id, .. } = outcome {
        rec.last_execution_id = Some(chain_id.clone());
    }

    let next = acteon_core::validate_cron_expr(&rec.cron_expr)
        .ok()
        .and_then(|cron| {
            acteon_core::validate_timezone(&rec.timezone)
                .ok()
                .and_then(|tz| acteon_core::next_occurrence(&cron, tz, &now))
        });

    let still_active = rec.enabled
        && next.is_some()
        && rec.ends_at.is_none_or(|ends| next.unwrap() <= ends)
        && rec
            .max_executions
            .is_none_or(|max| rec.execution_count < max);

    rec.next_execution_at = if still_active { next } else { None };

    let persisted = if let Ok(json) = serde_json::to_string(&rec) {
        match gw.encrypt_state_value(&json) {
            Ok(encrypted) => {
                match acteon_state::update_recurring_if_present(
                    store, &rec_key, obs_ver, &obs_val, &encrypted,
                )
                .await
                {
                    Ok(updated) => updated,
                    Err(e) => {
                        tracing::warn!(
                            recurring_id = %event.recurring_id,
                            error = %e,
                            "failed to persist post-dispatch recurring action state"
                        );
                        false
                    }
                }
            }
            Err(e) => {
                tracing::error!(
                    recurring_id = %event.recurring_id,
                    error = %e,
                    "refusing to persist plaintext recurring action after encryption failure"
                );
                false
            }
        }
    } else {
        false
    };

    if persisted {
        let pending_key = acteon_state::StateKey::new(
            event.namespace.as_str(),
            event.tenant.as_str(),
            acteon_state::KeyKind::PendingRecurring,
            &event.recurring_id,
        );
        if let Some(next_at) = rec.next_execution_at {
            let _ = acteon_state::set_pending_recurring(
                store,
                &pending_key,
                next_at.timestamp_millis(),
            )
            .await;
        } else {
            let _ = acteon_state::remove_pending_recurring(store, &pending_key).await;
        }
    }
}
