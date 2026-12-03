//! Phase 10 Item 1 V2: background reconciler for stuck `Approving`
//! `BusApproval` rows.
//!
//! V1 (the state-machine refactor in `api/bus.rs`) closes the
//! visibility gap: a successful produce + failed CAS leaves the
//! row in `Approving`, not `Pending`. V2 (this module) automates
//! the retry — instead of asking an operator to call `approve`
//! again on every stuck row, a periodic sweep does it.
//!
//! The retry semantics are unchanged from the manual path:
//! re-produce with the same `acteon.tool.call_id` (so consumer-
//! side dedup catches duplicate Kafka records), CAS Approving →
//! Approved on success.
//!
//! Min age before retry: 30 s by default. That's well past
//! typical produce latency, so the reconciler doesn't race the
//! approve handler still mid-flight.

#![cfg(feature = "bus")]

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use acteon_bus::SharedBackend;
use acteon_core::{BusApproval, BusApprovalStatus};
use acteon_state::{
    KeyKind, StateKey, StateStore,
    scan::{ScanBudget, ScanProgress, ScanStats},
};

/// How long an `Approving` row must have sat unchanged before the
/// reconciler is willing to retry it. Set well past the typical
/// produce latency so a slow request the approve handler is still
/// processing doesn't get a duplicate produce queued behind it.
pub const DEFAULT_RECONCILER_MIN_AGE: Duration = Duration::from_secs(30);

/// How often the sweep runs. Default 60 s — operator-grade
/// timescale; rows are visibly stuck in the admin UI within at most
/// one tick of the produce failing.
pub const DEFAULT_RECONCILER_INTERVAL: Duration = Duration::from_secs(60);

/// Configuration knobs for the reconciler. Tuned by tests; defaults
/// are documented constants above.
#[derive(Debug, Clone)]
pub struct BusReconcilerConfig {
    pub interval: Duration,
    pub min_age: Duration,
    pub scan_budget: ScanBudget,
}

impl Default for BusReconcilerConfig {
    fn default() -> Self {
        Self {
            interval: DEFAULT_RECONCILER_INTERVAL,
            min_age: DEFAULT_RECONCILER_MIN_AGE,
            scan_budget: ScanBudget {
                max_records: 64,
                max_pages: 2,
                page_size: 64,
                max_duration: Duration::from_secs(2),
            },
        }
    }
}

/// Spawn the bus-approval reconciler on a tokio task. Returns the
/// `JoinHandle` so the caller can keep the task alive for the
/// lifetime of the server (or shut it down explicitly via abort).
pub fn spawn_bus_approval_reconciler(
    state: Arc<dyn StateStore>,
    backend: SharedBackend,
    cfg: &BusReconcilerConfig,
) -> JoinHandle<()> {
    spawn_bus_approval_reconciler_with_shutdown(state, backend, cfg, CancellationToken::new())
}

/// Cancellable variant. Cancellation stops discovery/admission, then allows the
/// already admitted delivery to finish its publication/receipt protocol.
pub fn spawn_bus_approval_reconciler_with_shutdown(
    state: Arc<dyn StateStore>,
    backend: SharedBackend,
    cfg: &BusReconcilerConfig,
    stop: CancellationToken,
) -> JoinHandle<()> {
    let cfg = cfg.clone();
    tokio::spawn(async move {
        let approvals = crate::bus_delivery::ApprovalOperations::new(state.clone(), backend);
        let mut timer = tokio::time::interval(cfg.interval);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        timer.tick().await;
        let mut reconciler = BusApprovalReconciler::default();
        loop {
            tokio::select! {
                biased;
                () = stop.cancelled() => break,
                _ = timer.tick() => {},
            }
            if let Err(error) = reconciler.tick_owned(&approvals, &cfg, &stop).await {
                warn!(%error, "bus approval reconciler tick failed");
            }
        }
    })
}

/// Resumable discovery; canonical approval state remains authoritative. Restart
/// rescans from the beginning, and the shared delivery service fences every retry.
#[derive(Default)]
pub struct BusApprovalReconciler {
    progress: ScanProgress,
}

impl BusApprovalReconciler {
    pub async fn tick(
        &mut self,
        state: &dyn StateStore,
        backend: &SharedBackend,
        cfg: &BusReconcilerConfig,
        stop: &CancellationToken,
    ) -> Result<(usize, ScanStats), Box<dyn std::error::Error + Send + Sync>> {
        self.tick_inner(state, backend, None, cfg, stop).await
    }

    async fn tick_owned(
        &mut self,
        approvals: &crate::bus_delivery::ApprovalOperations,
        cfg: &BusReconcilerConfig,
        stop: &CancellationToken,
    ) -> Result<(usize, ScanStats), Box<dyn std::error::Error + Send + Sync>> {
        self.tick_inner(
            approvals.state_store(),
            approvals.backend(),
            Some(approvals),
            cfg,
            stop,
        )
        .await
    }

    async fn tick_inner(
        &mut self,
        state: &dyn StateStore,
        backend: &SharedBackend,
        approvals: Option<&crate::bus_delivery::ApprovalOperations>,
        cfg: &BusReconcilerConfig,
        stop: &CancellationToken,
    ) -> Result<(usize, ScanStats), Box<dyn std::error::Error + Send + Sync>> {
        let started = tokio::time::Instant::now();
        let mut tick = self.progress.tick(cfg.scan_budget)?;
        let mut retried = 0;
        loop {
            let row = tokio::select! {
                biased;
                () = stop.cancelled() => break,
                result = tick.next(|after, limit| async move {
                    state.scan_keys_by_kind_page_bounded(KeyKind::BusApproval, after.as_deref(), limit).await
                }) => result?,
            };
            let Some((key, raw)) = row else {
                break;
            };
            retried += usize::from(
                retry_row_inner(state, backend, approvals, cfg.min_age, &key, &raw).await,
            );
        }
        let counts = tick.stats();
        debug!(
            worker = "bus_approval", records = counts.records, examined = counts.examined,
            pages = counts.pages, backend_requests = counts.backend_requests,
            migration_pages = counts.migration_pages, complete = counts.traversal_complete,
            exhausted = ?counts.exhausted, cancelled = stop.is_cancelled(), retried,
            elapsed_ms = started.elapsed().as_millis(), "bus approval recovery scan turn",
        );
        Ok((retried, counts))
    }
}

/// Explicit whole-store maintenance sweep, retained for existing callers and
/// tests. Periodic recovery uses [`BusApprovalReconciler::tick`] instead.
pub async fn run_once(
    state: &dyn StateStore,
    backend: &SharedBackend,
    min_age: Duration,
) -> Result<usize, Box<dyn std::error::Error + Send + Sync>> {
    let entries = state.scan_keys_by_kind(KeyKind::BusApproval).await?;
    let mut retried = 0;
    for (key, raw) in entries {
        retried += usize::from(retry_row(state, backend, min_age, &key, &raw).await);
    }
    Ok(retried)
}

async fn retry_row(
    state: &dyn StateStore,
    backend: &SharedBackend,
    min_age: Duration,
    key_str: &str,
    raw: &str,
) -> bool {
    retry_row_inner(state, backend, None, min_age, key_str, raw).await
}

async fn retry_row_inner(
    state: &dyn StateStore,
    backend: &SharedBackend,
    operations: Option<&crate::bus_delivery::ApprovalOperations>,
    min_age: Duration,
    key_str: &str,
    raw: &str,
) -> bool {
    let now = Utc::now();
    let min_age_chrono =
        chrono::Duration::from_std(min_age).unwrap_or_else(|_| chrono::Duration::seconds(30));
    let Ok(approval) = serde_json::from_str::<BusApproval>(raw) else {
        // Corrupt rows are a real possibility on a long-running
        // system. Skip and let the operator notice via the admin
        // UI rather than crashing the reconciler.
        warn!(key = %key_str, "skipping unparsable bus approval row");
        return false;
    };
    let expected = StateKey::new(
        approval.namespace.as_str(),
        approval.tenant.as_str(),
        KeyKind::BusApproval,
        approval.approval_id.as_str(),
    )
    .canonical();
    if key_str != expected {
        warn!(key = %key_str, "skipping bus approval with mismatched canonical identity");
        return false;
    }
    if approval.status != BusApprovalStatus::Approving || approval.delivery_error.is_some() {
        return false;
    }
    if approval.kind != acteon_core::PauseKind::OperatorApproval {
        // The reconciler retries a parked-envelope produce; a
        // task-pause approval has no envelope to produce. Such a
        // row should never reach `Approving`, but skip defensively.
        return false;
    }
    // Don't race the approve handler. Use `decided_at` (set when
    // the row entered Approving) as the age anchor.
    let decided_at = if let Some(t) = approval.decided_at {
        t
    } else {
        warn!(
            approval_id = %approval.approval_id,
            "Approving row has no decided_at; treating as stale and retrying",
        );
        // Without a `decided_at` we can't gauge age. Treat as
        // ancient so the retry runs.
        DateTime::<Utc>::MIN_UTC
    };
    if now - decided_at < min_age_chrono {
        debug!(
            approval_id = %approval.approval_id,
            "skipping recent Approving row",
        );
        return false;
    }
    let result = if let Some(operations) = operations {
        operations
            .deliver(
                &approval.namespace,
                &approval.tenant,
                &approval.approval_id,
                false,
            )
            .await
    } else {
        crate::bus_delivery::deliver_approval(
            state,
            backend,
            &approval.namespace,
            &approval.tenant,
            &approval.approval_id,
            false,
        )
        .await
    };
    match result {
        Ok(delivery) if delivery.finalized => {
            info!(
                approval_id = %approval.approval_id,
                call_id = %approval.correlation_token(),
                "reconciler approved stuck row",
            );
            true
        }
        Ok(_) => {
            warn!(approval_id = %approval.approval_id, "reconciler published; finalization uncertain");
            false
        }
        Err(e) => {
            warn!(
                approval_id = %approval.approval_id,
                error = %e,
                "reconciler retry failed; row remains Approving",
            );
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acteon_state::StateKey;

    use std::collections::HashMap;

    use acteon_bus::MemoryBackend;
    use acteon_core::{BusApprovalEnvelope, Conversation, ToolCall, Topic};
    use acteon_state_memory::MemoryStateStore;

    async fn setup() -> (
        Arc<dyn StateStore>,
        SharedBackend,
        Conversation,
        BusApproval,
    ) {
        let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
        let backend: SharedBackend = MemoryBackend::new();
        let topic = Topic::new("conversations-events", "agents", "demo");
        backend.create_topic(&topic).await.unwrap();
        let topic_key = StateKey::new(
            "agents",
            "demo",
            KeyKind::BusTopic,
            topic.kafka_topic_name(),
        );
        state
            .set(&topic_key, &serde_json::to_string(&topic).unwrap(), None)
            .await
            .unwrap();
        let mut conv = Conversation::new("thread-1", "agents", "demo");
        conv.participants = vec!["planner-1".into()];
        let conv_key = StateKey::new("agents", "demo", KeyKind::BusConversation, "thread-1");
        state
            .set(&conv_key, &serde_json::to_string(&conv).unwrap(), None)
            .await
            .unwrap();
        let mut call = ToolCall::new("call-1", "billing.refund", serde_json::json!({"usd": 42}));
        call.sender = Some("planner-1".into());
        call.correlation_id = Some("trace-1".into());
        let now = Utc::now();
        // Decided 60 seconds ago — older than the test's min_age.
        let decided_at = now - chrono::Duration::seconds(60);
        let approval = BusApproval {
            approval_id: "appr-1".into(),
            namespace: "agents".into(),
            tenant: "demo".into(),
            kind: acteon_core::PauseKind::OperatorApproval,
            conversation_id: Some(conv.conversation_id.clone()),
            reason: Some("paid action".into()),
            envelope: Some(BusApprovalEnvelope::ToolCall(call)),
            task_id: None,
            task_resolution: None,
            authorization_requirement: None,
            authorization_resolution: None,
            status: BusApprovalStatus::Approving,
            created_at: now - chrono::Duration::seconds(120),
            expires_at: now + chrono::Duration::hours(1),
            decided_by: Some("ops-1".into()),
            decided_at: Some(decided_at),
            decision_note: Some("verified PO".into()),
            produced_partition: None,
            produced_offset: None,
            produced_at: None,
            delivery_error: None,
            labels: HashMap::new(),
        };
        let approval_key = StateKey::new("agents", "demo", KeyKind::BusApproval, "appr-1");
        state
            .set(
                &approval_key,
                &serde_json::to_string(&approval).unwrap(),
                None,
            )
            .await
            .unwrap();
        (state, backend, conv, approval)
    }

    #[tokio::test]
    async fn bounded_ticks_reach_backlog_after_history_without_replaying_completed_work() {
        let (state, backend, conv, original) = setup().await;
        for i in 0..23 {
            let mut row = original.clone();
            row.approval_id = format!("{i:03}");
            row.status = BusApprovalStatus::Approved;
            let key = StateKey::new("agents", "demo", KeyKind::BusApproval, &row.approval_id);
            state
                .set(&key, &serde_json::to_string(&row).unwrap(), None)
                .await
                .unwrap();
        }
        let cfg = BusReconcilerConfig {
            min_age: Duration::ZERO,
            scan_budget: ScanBudget {
                max_records: 4,
                max_pages: 1,
                page_size: 4,
                max_duration: Duration::from_secs(2),
            },
            ..Default::default()
        };
        let stop = CancellationToken::new();
        let mut reconciler = BusApprovalReconciler::default();
        let mut retried = 0;
        for turn in 0..6 {
            let (count, stats) = reconciler
                .tick(&*state, &backend, &cfg, &stop)
                .await
                .unwrap();
            assert!(stats.records <= 4);
            assert!(stats.examined <= 5);
            assert_eq!(stats.pages, 1);
            assert_eq!(stats.traversal_complete, turn == 5);
            retried += count;
        }
        assert_eq!(retried, 1);
        // A full subsequent traversal sees the durable Approved state.
        for _ in 0..6 {
            assert_eq!(
                reconciler
                    .tick(&*state, &backend, &cfg, &stop)
                    .await
                    .unwrap()
                    .0,
                0
            );
        }
        let marks = backend
            .scan_topic_watermarks(&conv.effective_events_topic())
            .await
            .unwrap();
        assert_eq!(marks.high_water_marks.get(&0), Some(&1));
    }

    #[tokio::test]
    async fn cancellation_finishes_admitted_delivery_and_retains_unprocessed_page() {
        use acteon_state::testing::faults::{FaultStore, FaultTiming, ReadOperation};
        let (state, backend, _, mut second) = setup().await;
        second.approval_id = "appr-2".into();
        let second_key = StateKey::new("agents", "demo", KeyKind::BusApproval, "appr-2");
        state
            .set(&second_key, &serde_json::to_string(&second).unwrap(), None)
            .await
            .unwrap();
        let faults = Arc::new(FaultStore::new(state.clone()));
        let (reached, resume) = faults
            .pause_next_read(
                KeyKind::BusConversation,
                ReadOperation::Get,
                FaultTiming::After,
            )
            .unwrap();
        let stop = CancellationToken::new();
        let task = {
            let stop = stop.clone();
            let backend = backend.clone();
            let faults = faults.clone();
            tokio::spawn(async move {
                let cfg = BusReconcilerConfig {
                    min_age: Duration::ZERO,
                    ..Default::default()
                };
                let mut reconciler = BusApprovalReconciler::default();
                let result = reconciler
                    .tick(&*faults, &backend, &cfg, &stop)
                    .await
                    .unwrap();
                (reconciler, result)
            })
        };
        tokio::time::timeout(Duration::from_secs(5), reached)
            .await
            .unwrap()
            .unwrap();
        stop.cancel();
        resume.send(()).unwrap();
        let (mut reconciler, (retried, stats)) = task.await.unwrap();
        assert_eq!(retried, 1);
        assert_eq!(stats.records, 1);
        let row: BusApproval =
            serde_json::from_str(&state.get(&second_key).await.unwrap().unwrap()).unwrap();
        assert_eq!(row.status, BusApprovalStatus::Approving);
        let cfg = BusReconcilerConfig {
            min_age: Duration::ZERO,
            ..Default::default()
        };
        let (retried, stats) = reconciler
            .tick(&*state, &backend, &cfg, &stop)
            .await
            .unwrap();
        assert_eq!(retried, 0);
        assert_eq!(stats.pages, 0);
        let (retried, stats) = reconciler
            .tick(&*state, &backend, &cfg, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(retried, 1);
        assert_eq!(
            stats.pages, 0,
            "continue the retained page without rereading"
        );
    }

    #[tokio::test]
    async fn a_scan_hint_cannot_redirect_recovery_to_another_canonical_identity() {
        let (state, backend, conv, original) = setup().await;
        assert!(
            !retry_row(
                &*state,
                &backend,
                Duration::ZERO,
                "another:tenant:bus_approval:wrong-id",
                &serde_json::to_string(&original).unwrap()
            )
            .await
        );
        let marks = backend
            .scan_topic_watermarks(&conv.effective_events_topic())
            .await
            .unwrap();
        assert!(marks.high_water_marks.values().all(|offset| *offset == 0));
    }

    #[tokio::test]
    async fn publication_with_failed_finalization_remains_recoverable() {
        use acteon_state::testing::faults::{FaultStore, FaultTiming, WriteOperation};
        for timing in [FaultTiming::Before, FaultTiming::After] {
            let (state, backend, conv, original) = setup().await;
            let faults = FaultStore::new(state.clone());
            // First CAS fences preparation; second records publication.
            faults
                .fail_after_matches(
                    KeyKind::BusApproval,
                    WriteOperation::CompareAndSwap,
                    timing,
                    1,
                )
                .unwrap();
            let delivered = crate::bus_delivery::deliver_approval(
                &faults, &backend, "agents", "demo", "appr-1", true,
            )
            .await
            .unwrap();
            assert!(!delivered.finalized);
            assert_eq!(delivered.approval.status, BusApprovalStatus::Approving);
            assert_eq!(delivered.approval.decided_by, original.decided_by);
            assert_eq!(delivered.approval.decided_at, original.decided_at);
            assert_eq!(delivered.receipt.offset, 0);
            assert_eq!(faults.consumed(), 1);
            // Restart recovery against the underlying store. Before-write
            // failure republishes; lost acknowledgement discovers Approved.
            let recovered = run_once(&*state, &backend, Duration::ZERO).await.unwrap();
            assert_eq!(recovered, usize::from(timing == FaultTiming::Before));
            let key = StateKey::new("agents", "demo", KeyKind::BusApproval, "appr-1");
            let current: BusApproval =
                serde_json::from_str(&state.get(&key).await.unwrap().unwrap()).unwrap();
            assert_eq!(current.status, BusApprovalStatus::Approved);
            assert_eq!(current.decided_by, original.decided_by);
            assert_eq!(current.decided_at, original.decided_at);
            assert_eq!(current.decision_note, original.decision_note);
            use futures::StreamExt;
            let mut records = backend
                .scan_topic(
                    &conv.effective_events_topic(),
                    acteon_bus::ScanFrom::Earliest,
                )
                .await
                .unwrap();
            let first = records.next().await.unwrap().unwrap();
            assert_eq!(
                first.headers.get("acteon.tool.call_id").map(String::as_str),
                Some("call-1")
            );
            if recovered == 1 {
                let duplicate = records.next().await.unwrap().unwrap();
                assert_eq!(duplicate.headers, first.headers);
                assert_eq!(duplicate.payload, first.payload);
                assert_eq!(duplicate.key, first.key);
            }
        }
    }

    #[tokio::test]
    async fn concurrent_attempts_keep_first_receipt_and_original_decision() {
        use acteon_state::testing::faults::{FaultStore, FaultTiming, WriteOperation};
        let (state, backend, conv, original) = setup().await;
        let faults = Arc::new(FaultStore::new(state.clone()));
        let resume = faults
            .pause_next(
                KeyKind::BusApproval,
                WriteOperation::CompareAndSwap,
                FaultTiming::After,
            )
            .unwrap();
        let manual = {
            let faults = faults.clone();
            let backend = backend.clone();
            tokio::spawn(async move {
                crate::bus_delivery::deliver_approval(
                    &*faults, &backend, "agents", "demo", "appr-1", true,
                )
                .await
            })
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            while faults.consumed() == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            run_once(&*state, &backend, Duration::ZERO).await.unwrap(),
            1
        );
        resume.send(()).unwrap();
        let delivered = manual.await.unwrap().unwrap();
        assert!(delivered.finalized);
        assert_eq!(delivered.receipt.offset, 1, "this attempt's actual receipt");
        assert_eq!(
            delivered.approval.produced_offset,
            Some(0),
            "first durable receipt wins"
        );
        assert_eq!(delivered.approval.decided_by, original.decided_by);
        assert_eq!(delivered.approval.decided_at, original.decided_at);
        let watermarks = backend
            .scan_topic_watermarks(&conv.effective_events_topic())
            .await
            .unwrap();
        assert_eq!(watermarks.high_water_marks.get(&0), Some(&2));
        assert_eq!(
            run_once(&*state, &backend, Duration::ZERO).await.unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn stale_preparation_cannot_publish_or_block_a_finalized_approval() {
        use acteon_state::testing::faults::{FaultStore, FaultTiming, ReadOperation};
        for corrupt_binding in [false, true] {
            let (state, backend, conv, _) = setup().await;
            let faults = Arc::new(FaultStore::new(state.clone()));
            let (reached, resume) = faults
                .pause_next_read(
                    KeyKind::BusConversation,
                    ReadOperation::Get,
                    FaultTiming::After,
                )
                .unwrap();
            let manual = {
                let faults = faults.clone();
                let backend = backend.clone();
                tokio::spawn(async move {
                    crate::bus_delivery::deliver_approval(
                        &*faults, &backend, "agents", "demo", "appr-1", true,
                    )
                    .await
                })
            };
            reached.await.unwrap();
            assert_eq!(
                run_once(&*state, &backend, Duration::ZERO).await.unwrap(),
                1
            );
            if corrupt_binding {
                state
                    .set(
                        &StateKey::new(
                            "agents",
                            "demo",
                            KeyKind::BusTopic,
                            conv.effective_events_topic(),
                        ),
                        "corrupt",
                        None,
                    )
                    .await
                    .unwrap();
            }
            resume.send(()).unwrap();
            assert!(manual.await.unwrap().is_err());
            let key = StateKey::new("agents", "demo", KeyKind::BusApproval, "appr-1");
            let current: BusApproval =
                serde_json::from_str(&state.get(&key).await.unwrap().unwrap()).unwrap();
            assert_eq!(current.status, BusApprovalStatus::Approved);
            assert!(current.delivery_error.is_none());
            let watermarks = backend
                .scan_topic_watermarks(&conv.effective_events_topic())
                .await
                .unwrap();
            assert_eq!(watermarks.high_water_marks.get(&0), Some(&1));
        }
    }

    #[tokio::test]
    async fn transport_failure_does_not_block_restart_recovery() {
        let (state, backend, conv, _) = setup().await;
        backend
            .delete_topic(&conv.effective_events_topic())
            .await
            .unwrap();
        assert_eq!(
            run_once(&*state, &backend, Duration::ZERO).await.unwrap(),
            0
        );
        let key = StateKey::new("agents", "demo", KeyKind::BusApproval, "appr-1");
        let current: BusApproval =
            serde_json::from_str(&state.get(&key).await.unwrap().unwrap()).unwrap();
        assert_eq!(current.status, BusApprovalStatus::Approving);
        assert!(current.delivery_error.is_none());
        backend
            .create_topic(&Topic::new("conversations-events", "agents", "demo"))
            .await
            .unwrap();
        assert_eq!(
            run_once(&*state, &backend, Duration::ZERO).await.unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn reconciler_never_publishes_an_approval_rejected_by_current_schema() {
        let (state, backend, conv, _) = setup().await;
        let mut topic = Topic::new("conversations-events", "agents", "demo");
        topic.schema_subject = Some("approval-envelope".into());
        topic.schema_version = Some(1);
        let schema = acteon_core::Schema::new(
            "approval-envelope",
            1,
            "agents",
            "demo",
            serde_json::json!(false),
        );
        let topic_key = StateKey::new(
            "agents",
            "demo",
            KeyKind::BusTopic,
            conv.effective_events_topic(),
        );
        let schema_key = StateKey::new("agents", "demo", KeyKind::BusSchema, schema.id());
        state
            .set(&topic_key, &serde_json::to_string(&topic).unwrap(), None)
            .await
            .unwrap();
        state
            .set(&schema_key, &serde_json::to_string(&schema).unwrap(), None)
            .await
            .unwrap();
        let before = backend
            .scan_topic_watermarks(&conv.effective_events_topic())
            .await
            .unwrap();

        run_once(&*state, &backend, Duration::from_secs(5))
            .await
            .unwrap();

        let after = backend
            .scan_topic_watermarks(&conv.effective_events_topic())
            .await
            .unwrap();
        assert_eq!(
            after.high_water_marks, before.high_water_marks,
            "schema-invalid approvals must not publish during recovery"
        );
        let key = StateKey::new("agents", "demo", KeyKind::BusApproval, "appr-1");
        let approval: BusApproval =
            serde_json::from_str(&state.get(&key).await.unwrap().unwrap()).unwrap();
        assert_ne!(approval.status, BusApprovalStatus::Approved);
    }

    #[tokio::test]
    async fn reconciler_retries_stuck_approving_row() {
        let (state, backend, _conv, _approval) = setup().await;
        let n = run_once(&*state, &backend, Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(n, 1, "exactly one row should have been retried");
        // Row must now be Approved with a produced offset.
        let key = StateKey::new("agents", "demo", KeyKind::BusApproval, "appr-1");
        let raw = state.get(&key).await.unwrap().unwrap();
        let final_row: BusApproval = serde_json::from_str(&raw).unwrap();
        assert_eq!(final_row.status, BusApprovalStatus::Approved);
        assert!(final_row.produced_offset.is_some());
        // Decision metadata is preserved (the original `decided_by`
        // sticks; the reconciler doesn't overwrite audit).
        assert_eq!(final_row.decided_by.as_deref(), Some("ops-1"));
    }

    #[tokio::test]
    async fn reconciler_skips_recent_rows() {
        // Decided just now → reconciler should leave it alone for
        // its min_age window.
        let (state, backend, _conv, _approval) = setup().await;
        let key = StateKey::new("agents", "demo", KeyKind::BusApproval, "appr-1");
        let raw = state.get(&key).await.unwrap().unwrap();
        let mut a: BusApproval = serde_json::from_str(&raw).unwrap();
        a.decided_at = Some(Utc::now());
        state
            .set(&key, &serde_json::to_string(&a).unwrap(), None)
            .await
            .unwrap();

        let n = run_once(&*state, &backend, Duration::from_secs(30))
            .await
            .unwrap();
        assert_eq!(n, 0, "recent row should be skipped");
        let raw = state.get(&key).await.unwrap().unwrap();
        let after: BusApproval = serde_json::from_str(&raw).unwrap();
        assert_eq!(after.status, BusApprovalStatus::Approving);
    }

    #[tokio::test]
    async fn reconciler_idempotent_on_already_approved_row() {
        // If the handler raced ahead and already transitioned the row
        // to Approved between our scan and our CAS, the reconciler
        // must not regress it.
        let (state, backend, _conv, _approval) = setup().await;
        let key = StateKey::new("agents", "demo", KeyKind::BusApproval, "appr-1");
        let raw = state.get(&key).await.unwrap().unwrap();
        let mut a: BusApproval = serde_json::from_str(&raw).unwrap();
        a.status = BusApprovalStatus::Approved;
        a.produced_partition = Some(0);
        a.produced_offset = Some(99);
        state
            .set(&key, &serde_json::to_string(&a).unwrap(), None)
            .await
            .unwrap();

        let n = run_once(&*state, &backend, Duration::from_secs(5))
            .await
            .unwrap();
        // The row was already Approved — reconciler skips it.
        assert_eq!(n, 0);
        let raw = state.get(&key).await.unwrap().unwrap();
        let after: BusApproval = serde_json::from_str(&raw).unwrap();
        assert_eq!(after.status, BusApprovalStatus::Approved);
        assert_eq!(after.produced_offset, Some(99));
    }
}
