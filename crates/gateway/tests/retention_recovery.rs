use std::{sync::Arc, time::Duration};

use acteon_gateway::{
    BackgroundConfig, BackgroundJob, BackgroundProcessor, BackgroundProcessorBuilder,
    GatewayMetrics, GroupManager,
};
use acteon_state::{
    KeyKind, StateKey, StateStore,
    scan::ScanBudget,
    testing::faults::{FaultStore, FaultTiming, ReadOperation, WriteOperation},
};
use acteon_state_memory::MemoryStateStore;
use acteon_time::{Clock, ManualClock};
use futures::poll;
use serde_json::json;

struct Fixture {
    clock: Arc<ManualClock>,
    state: Arc<MemoryStateStore>,
    fault: Arc<FaultStore>,
}

impl Fixture {
    fn gateway(&self) -> acteon_gateway::Gateway {
        acteon_gateway::GatewayBuilder::new()
            .clock(self.clock.clone())
            .state(self.fault.clone())
            .lock(Arc::new(
                acteon_state_memory::MemoryDistributedLock::with_clock(self.clock.clone()),
            ))
            .build()
            .unwrap()
    }
    fn cleanup_worker(&self) -> BackgroundProcessor {
        let gateway = Arc::new(
            acteon_gateway::GatewayBuilder::new()
                .clock(self.clock.clone())
                .state(self.fault.clone())
                .lock(Arc::new(
                    acteon_state_memory::MemoryDistributedLock::with_clock(self.clock.clone()),
                ))
                .build()
                .unwrap(),
        );
        self.builder(3).gateway(gateway).build().unwrap().0
    }

    async fn history(&self) -> StateKey {
        let key = StateKey::new(
            "ns",
            "tenant",
            KeyKind::Custom("exec_history".into()),
            "row-000:00000001",
        );
        self.state.set(&key, "old", None).await.unwrap();
        self.state
            .set(
                &StateKey::new(
                    "ns",
                    "tenant",
                    KeyKind::Custom("exec_history_seq".into()),
                    "row-000",
                ),
                "1",
                None,
            )
            .await
            .unwrap();
        key
    }
    fn new() -> Self {
        let clock = Arc::new(ManualClock::new(
            chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
        ));
        let state = Arc::new(MemoryStateStore::with_clock(clock.clone()));
        let fault = Arc::new(FaultStore::new(state.clone()));
        Self {
            clock,
            state,
            fault,
        }
    }

    fn worker(&self, records: usize) -> BackgroundProcessor {
        self.builder(records).build().unwrap().0
    }

    fn builder(&self, records: usize) -> BackgroundProcessorBuilder {
        BackgroundProcessorBuilder::new()
            .clock(self.clock.clone())
            .state(self.fault.clone())
            .group_manager(Arc::new(GroupManager::with_clock(self.clock.clone())))
            .metrics(Arc::new(GatewayMetrics::default()))
            .config(BackgroundConfig {
                enable_retention_reaper: true,
                recovery_budget: ScanBudget {
                    max_records: records,
                    max_pages: 1,
                    page_size: records,
                    max_duration: Duration::from_secs(10),
                },
                ..Default::default()
            })
    }

    async fn policy(&self, tenant: &str, held: bool) {
        self.state
            .set(
                &StateKey::new("_system", "_retention", KeyKind::Retention, tenant),
                &json!({"id":tenant,"namespace":"ns","tenant":tenant,"enabled":true,
                "state_ttl_seconds":1,"event_ttl_seconds":1,"compliance_hold":held,
                "created_at":self.clock.now(),"updated_at":self.clock.now()})
                .to_string(),
                None,
            )
            .await
            .unwrap();
    }

    async fn records(&self, tenant: &str, count: usize) {
        for kind in [KeyKind::Chain, KeyKind::EventState] {
            for index in 0..count {
                self.state
                    .set(
                        &StateKey::new("ns", tenant, kind.clone(), format!("row-{index:03}")),
                        &json!({"status":"completed","state":"resolved",
                        "started_at":self.clock.now() - chrono::Duration::seconds(10),
                        "updated_at":self.clock.now() - chrono::Duration::seconds(10)})
                        .to_string(),
                        None,
                    )
                    .await
                    .unwrap();
            }
        }
    }

    async fn remaining(&self, kind: KeyKind) -> usize {
        self.state.scan_keys_by_kind(kind).await.unwrap().len()
    }
}

#[tokio::test]
async fn retention_bounds_each_population_and_resumes_after_deletions() {
    let fixture = Fixture::new();
    fixture.policy("tenant", false).await;
    fixture.records("tenant", 9).await;
    let mut worker = fixture.worker(3);
    for expected in [6, 3, 0] {
        worker.tick(BackgroundJob::Retention).await.unwrap();
        assert_eq!(fixture.remaining(KeyKind::Chain).await, expected);
        assert_eq!(fixture.remaining(KeyKind::EventState).await, expected);
    }
}

#[tokio::test]
async fn retention_waits_for_a_complete_policy_snapshot() {
    let fixture = Fixture::new();
    for tenant in ["a", "b", "c", "d"] {
        fixture.policy(tenant, false).await;
        fixture.records(tenant, 1).await;
    }
    let mut worker = fixture.worker(2);
    worker.tick(BackgroundJob::Retention).await.unwrap();
    assert_eq!(fixture.remaining(KeyKind::Chain).await, 4);
    assert_eq!(fixture.remaining(KeyKind::EventState).await, 4);
    // A restart loses staging and cursors together, and must start a fresh
    // traversal before publishing any policy snapshot.
    worker = fixture.worker(2);
    worker.tick(BackgroundJob::Retention).await.unwrap();
    assert_eq!(fixture.remaining(KeyKind::Chain).await, 4);
    assert_eq!(fixture.remaining(KeyKind::EventState).await, 4);
    for expected in [2, 0] {
        worker.tick(BackgroundJob::Retention).await.unwrap();
        assert_eq!(fixture.remaining(KeyKind::Chain).await, expected);
        assert_eq!(fixture.remaining(KeyKind::EventState).await, expected);
    }
}

#[tokio::test]
async fn reopened_event_survives_an_in_flight_retention_delete() {
    let fixture = Fixture::new();
    fixture.policy("tenant", false).await;
    fixture.records("tenant", 1).await;
    let mut worker = fixture.worker(3);
    let resume = fixture
        .fault
        .pause_next(
            KeyKind::EventState,
            WriteOperation::CompareAndDelete,
            FaultTiming::Before,
        )
        .unwrap();
    let mut tick = Box::pin(worker.tick(BackgroundJob::Retention));
    assert!(poll!(&mut tick).is_pending());
    let key = StateKey::new("ns", "tenant", KeyKind::EventState, "row-000");
    let reopened = json!({"state":"open","updated_at":fixture.clock.now()}).to_string();
    fixture.state.set(&key, &reopened, None).await.unwrap();
    resume.send(()).unwrap();
    tick.await.unwrap();
    assert_eq!(fixture.state.get(&key).await.unwrap(), Some(reopened));
}

#[tokio::test]
async fn recreated_event_with_a_restarted_version_survives_retention() {
    let fixture = Fixture::new();
    fixture.policy("tenant", false).await;
    fixture.records("tenant", 1).await;
    let key = StateKey::new("ns", "tenant", KeyKind::EventState, "row-000");
    let old_version = fixture.state.get_versioned(&key).await.unwrap().unwrap().1;
    let mut worker = fixture.worker(3);
    let resume = fixture
        .fault
        .pause_next(
            KeyKind::EventState,
            WriteOperation::CompareAndDelete,
            FaultTiming::Before,
        )
        .unwrap();
    let mut tick = Box::pin(worker.tick(BackgroundJob::Retention));
    assert!(poll!(&mut tick).is_pending());
    fixture.state.delete(&key).await.unwrap();
    let reopened = json!({"state":"open","updated_at":fixture.clock.now()}).to_string();
    fixture.state.set(&key, &reopened, None).await.unwrap();
    assert_eq!(
        fixture.state.get_versioned(&key).await.unwrap().unwrap().1,
        old_version
    );
    resume.send(()).unwrap();
    tick.await.unwrap();
    assert_eq!(fixture.state.get(&key).await.unwrap(), Some(reopened));
}

#[tokio::test]
async fn current_policy_hold_applies_while_a_new_snapshot_is_incomplete() {
    let fixture = Fixture::new();
    for tenant in ["a", "b", "tenant"] {
        fixture.policy(tenant, false).await;
    }
    fixture.records("tenant", 3).await;
    let mut worker = fixture.worker(1);
    for _ in 0..3 {
        worker.tick(BackgroundJob::Retention).await.unwrap();
    }
    assert_eq!(fixture.remaining(KeyKind::Chain).await, 2);
    assert_eq!(fixture.remaining(KeyKind::EventState).await, 2);
    fixture.policy("tenant", true).await;
    // The new snapshot has only scanned tenant a, so its cached tenant policy
    // is still the old one. Each admitted row must reload the current policy.
    worker.tick(BackgroundJob::Retention).await.unwrap();
    assert_eq!(fixture.remaining(KeyKind::Chain).await, 2);
    assert_eq!(fixture.remaining(KeyKind::EventState).await, 2);
}

#[tokio::test]
async fn failed_delete_does_not_suppress_other_records_or_the_event_population() {
    let fixture = Fixture::new();
    fixture.policy("tenant", false).await;
    fixture.records("tenant", 3).await;
    fixture
        .fault
        .fail_next(
            KeyKind::Chain,
            WriteOperation::DeleteWithReceipt,
            FaultTiming::Before,
        )
        .unwrap();
    let mut worker = fixture.worker(3);
    worker.tick(BackgroundJob::Retention).await.unwrap();
    assert_eq!(fixture.fault.consumed(), 1);
    assert_eq!(fixture.remaining(KeyKind::Chain).await, 1);
    assert_eq!(fixture.remaining(KeyKind::EventState).await, 0);
    worker.tick(BackgroundJob::Retention).await.unwrap();
    assert_eq!(fixture.remaining(KeyKind::Chain).await, 0);
}

#[tokio::test]
async fn shutdown_finishes_one_admitted_retention_record_without_starting_another() {
    let fixture = Fixture::new();
    fixture.policy("tenant", false).await;
    fixture.records("tenant", 3).await;
    let (reached, resume) = fixture
        .fault
        .pause_next_read(
            KeyKind::Chain,
            ReadOperation::GetVersioned,
            FaultTiming::After,
        )
        .unwrap();
    let (mut worker, shutdown) = fixture.builder(3).build().unwrap();
    let running = tokio::spawn(async move {
        worker.run().await;
    });
    tokio::time::timeout(Duration::from_secs(5), reached)
        .await
        .unwrap()
        .unwrap();
    shutdown.send(()).await.unwrap();
    assert!(!running.is_finished());
    resume.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), running)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fixture.remaining(KeyKind::Chain).await, 2);
    assert_eq!(fixture.remaining(KeyKind::EventState).await, 3);
}

#[tokio::test]
async fn invalid_policy_snapshot_is_not_published_and_a_later_traversal_recovers() {
    let fixture = Fixture::new();
    for tenant in ["a", "b", "c", "d"] {
        fixture.policy(tenant, false).await;
        fixture.records(tenant, 1).await;
    }
    fixture
        .state
        .set(
            &StateKey::new("_system", "_retention", KeyKind::Retention, "d"),
            "corrupt",
            None,
        )
        .await
        .unwrap();
    let mut worker = fixture.worker(2);
    worker.tick(BackgroundJob::Retention).await.unwrap();
    assert!(worker.tick(BackgroundJob::Retention).await.is_err());
    assert_eq!(fixture.remaining(KeyKind::Chain).await, 4);
    assert_eq!(fixture.remaining(KeyKind::EventState).await, 4);
    fixture.policy("d", false).await;
    for expected in [4, 2, 0] {
        worker.tick(BackgroundJob::Retention).await.unwrap();
        assert_eq!(fixture.remaining(KeyKind::Chain).await, expected);
        assert_eq!(fixture.remaining(KeyKind::EventState).await, expected);
    }
}

#[tokio::test]
async fn retention_duration_that_cannot_be_represented_never_wraps_into_a_delete() {
    let fixture = Fixture::new();
    fixture.policy("tenant", false).await;
    fixture.records("tenant", 1).await;
    let key = StateKey::new("_system", "_retention", KeyKind::Retention, "tenant");
    let mut policy: serde_json::Value =
        serde_json::from_str(&fixture.state.get(&key).await.unwrap().unwrap()).unwrap();
    policy["state_ttl_seconds"] = json!(u64::MAX);
    policy["event_ttl_seconds"] = json!(u64::MAX);
    fixture
        .state
        .set(&key, &policy.to_string(), None)
        .await
        .unwrap();
    fixture
        .worker(3)
        .tick(BackgroundJob::Retention)
        .await
        .unwrap();
    assert_eq!(fixture.remaining(KeyKind::Chain).await, 1);
    assert_eq!(fixture.remaining(KeyKind::EventState).await, 1);
}

#[tokio::test]
async fn policy_hold_racing_a_chain_delete_keeps_the_chain_and_publishes_no_receipt() {
    let fixture = Fixture::new();
    fixture.policy("tenant", false).await;
    fixture.records("tenant", 1).await;
    let mut worker = fixture.worker(3);
    let (reached, resume) = fixture
        .fault
        .pause_next_read(
            KeyKind::Chain,
            ReadOperation::GetVersioned,
            FaultTiming::After,
        )
        .unwrap();
    let mut tick = Box::pin(worker.tick(BackgroundJob::Retention));
    assert!(poll!(&mut tick).is_pending());
    reached.await.unwrap();
    fixture.policy("tenant", true).await;
    resume.send(()).unwrap();
    tick.await.unwrap();
    assert_eq!(fixture.remaining(KeyKind::Chain).await, 1);
    assert_eq!(
        fixture
            .remaining(KeyKind::Custom("exec_history_retention".into()))
            .await,
        0
    );
}

#[tokio::test]
async fn policy_deletion_retries_when_history_allocation_crosses_its_seal() {
    let fixture = Fixture::new();
    fixture.policy("tenant", false).await;
    fixture.records("tenant", 1).await;
    let first = fixture.history().await;
    let counter = StateKey::new(
        "ns",
        "tenant",
        KeyKind::Custom("exec_history_seq".into()),
        "row-000",
    );
    let second = StateKey::new(
        "ns",
        "tenant",
        KeyKind::Custom("exec_history".into()),
        "row-000:00000002",
    );
    let resume = fixture
        .fault
        .pause_next(
            KeyKind::Chain,
            WriteOperation::DeleteWithReceipt,
            FaultTiming::Before,
        )
        .unwrap();
    let mut worker = fixture.worker(3);
    let mut tick = Box::pin(worker.tick(BackgroundJob::Retention));
    assert!(poll!(&mut tick).is_pending());
    fixture.state.increment(&counter, 1, None).await.unwrap();
    resume.send(()).unwrap();
    tick.await.unwrap();
    assert_eq!(
        fixture.remaining(KeyKind::Chain).await,
        1,
        "a new allocation must invalidate the old seal"
    );
    worker.tick(BackgroundJob::Retention).await.unwrap();
    assert_eq!(fixture.remaining(KeyKind::Chain).await, 0);
    // Resume the admitted append only after deletion. The committed boundary
    // must include its allocated sequence without relying on the event's arrival.
    fixture.state.set(&second, "delayed", None).await.unwrap();
    let mut cleanup = fixture.cleanup_worker();
    for _ in 0..12 {
        cleanup.tick(BackgroundJob::Cleanup).await.unwrap();
        cleanup.tick(BackgroundJob::PendingRepairs).await.unwrap();
    }
    assert!(fixture.state.get(&first).await.unwrap().is_none());
    assert!(fixture.state.get(&second).await.unwrap().is_none());
}

#[tokio::test]
async fn append_after_policy_deletion_cannot_recreate_history() {
    let fixture = Fixture::new();
    fixture.policy("tenant", false).await;
    fixture.records("tenant", 1).await;
    fixture.history().await;
    fixture
        .worker(3)
        .tick(BackgroundJob::Retention)
        .await
        .unwrap();
    assert_eq!(fixture.remaining(KeyKind::Chain).await, 0);
    fixture
        .gateway()
        .append_execution_history(
            "ns",
            "tenant",
            "row-000",
            acteon_core::ExecutionEventType::SearchAttributesUpserted {
                attributes: std::collections::HashMap::new(),
            },
            None,
        )
        .await;
    let second = StateKey::new(
        "ns",
        "tenant",
        KeyKind::Custom("exec_history".into()),
        "row-000:00000002",
    );
    assert!(fixture.state.get(&second).await.unwrap().is_none());
    let mut cleanup = fixture.cleanup_worker();
    for _ in 0..12 {
        cleanup.tick(BackgroundJob::Cleanup).await.unwrap();
        cleanup.tick(BackgroundJob::PendingRepairs).await.unwrap();
    }
    assert_eq!(
        fixture
            .remaining(KeyKind::Custom("exec_history".into()))
            .await,
        0
    );
    fixture
        .gateway()
        .append_execution_history(
            "ns",
            "tenant",
            "row-000",
            acteon_core::ExecutionEventType::ExecutionCompleted,
            Some(Duration::from_secs(10)),
        )
        .await;
    assert_eq!(
        fixture
            .remaining(KeyKind::Custom("exec_history".into()))
            .await,
        0
    );
}

#[tokio::test]
async fn failed_policy_delete_has_no_cleanup_authority_and_retry_commits_once() {
    let fixture = Fixture::new();
    fixture.policy("tenant", false).await;
    fixture.records("tenant", 1).await;
    let history = fixture.history().await;
    fixture
        .fault
        .fail_next(
            KeyKind::Chain,
            WriteOperation::DeleteWithReceipt,
            FaultTiming::Before,
        )
        .unwrap();
    let mut worker = fixture.worker(3);
    worker.tick(BackgroundJob::Retention).await.unwrap();
    assert_eq!(fixture.fault.consumed(), 1);
    assert_eq!(fixture.remaining(KeyKind::Chain).await, 1);
    assert_eq!(
        fixture
            .remaining(KeyKind::Custom("exec_history_retention".into()))
            .await,
        0
    );
    assert!(fixture.state.get(&history).await.unwrap().is_some());
    worker.tick(BackgroundJob::Retention).await.unwrap();
    assert_eq!(fixture.remaining(KeyKind::Chain).await, 0);
    assert_eq!(
        fixture
            .remaining(KeyKind::Custom("exec_history_retention".into()))
            .await,
        1
    );
}

#[tokio::test]
async fn lost_policy_delete_ack_is_recovered_without_the_canonical_chain_or_due_hint() {
    let fixture = Fixture::new();
    fixture.policy("tenant", false).await;
    fixture.records("tenant", 1).await;
    let old = fixture.history().await;
    fixture
        .fault
        .fail_next(
            KeyKind::Chain,
            WriteOperation::DeleteWithReceipt,
            FaultTiming::After,
        )
        .unwrap();
    fixture
        .worker(3)
        .tick(BackgroundJob::Retention)
        .await
        .unwrap();
    assert_eq!(fixture.fault.consumed(), 1);
    assert_eq!(fixture.remaining(KeyKind::Chain).await, 0);
    assert_eq!(
        fixture
            .remaining(KeyKind::Custom("exec_history_retention".into()))
            .await,
        1
    );
    assert!(
        fixture
            .state
            .get_expired_timeouts(fixture.clock.now().timestamp_millis())
            .await
            .unwrap()
            .is_empty()
    );
    let newer = StateKey::new(
        "ns",
        "tenant",
        KeyKind::Custom("exec_history".into()),
        "row-000:00000099",
    );
    fixture.state.set(&newer, "newer", None).await.unwrap();
    let mut recovered = fixture.cleanup_worker();
    recovered.tick(BackgroundJob::Cleanup).await.unwrap();
    for _ in 0..6 {
        recovered.tick(BackgroundJob::PendingRepairs).await.unwrap();
    }
    assert!(fixture.state.get(&old).await.unwrap().is_none());
    assert_eq!(
        fixture.state.get(&newer).await.unwrap().as_deref(),
        Some("newer")
    );
}

#[tokio::test]
async fn policy_cleanup_reloads_a_hold_and_later_ttl_extension_after_owner_deletion() {
    let fixture = Fixture::new();
    fixture.policy("tenant", false).await;
    fixture.records("tenant", 1).await;
    let old = fixture.history().await;
    fixture
        .worker(3)
        .tick(BackgroundJob::Retention)
        .await
        .unwrap();
    fixture.policy("tenant", true).await;
    let mut cleanup = fixture.cleanup_worker();
    for _ in 0..4 {
        cleanup.tick(BackgroundJob::PendingRepairs).await.unwrap();
    }
    assert!(fixture.state.get(&old).await.unwrap().is_some());
    let key = StateKey::new("_system", "_retention", KeyKind::Retention, "tenant");
    fixture.policy("tenant", false).await;
    let mut policy: serde_json::Value =
        serde_json::from_str(&fixture.state.get(&key).await.unwrap().unwrap()).unwrap();
    policy["state_ttl_seconds"] = json!(100);
    fixture
        .state
        .set(&key, &policy.to_string(), None)
        .await
        .unwrap();
    fixture.clock.advance_to(Duration::from_secs(6)).unwrap();
    for _ in 0..6 {
        cleanup.tick(BackgroundJob::PendingRepairs).await.unwrap();
    }
    assert!(fixture.state.get(&old).await.unwrap().is_some());
    fixture.clock.advance_to(Duration::from_secs(101)).unwrap();
    for _ in 0..6 {
        cleanup.tick(BackgroundJob::PendingRepairs).await.unwrap();
    }
    assert!(fixture.state.get(&old).await.unwrap().is_none());
}

#[tokio::test]
async fn policy_deletion_preserves_a_later_native_history_deadline() {
    let fixture = Fixture::new();
    fixture.policy("tenant", false).await;
    fixture.records("tenant", 1).await;
    let old = fixture.history().await;
    let key = StateKey::new("ns", "tenant", KeyKind::Chain, "row-000");
    let mut chain: serde_json::Value =
        serde_json::from_str(&fixture.state.get(&key).await.unwrap().unwrap()).unwrap();
    chain["history_retention"] = json!({"intent_id":"native", "expires_at":fixture.clock.now() + chrono::Duration::seconds(60), "high_water":1, "applied":true});
    fixture
        .state
        .set(&key, &chain.to_string(), None)
        .await
        .unwrap();
    fixture
        .worker(3)
        .tick(BackgroundJob::Retention)
        .await
        .unwrap();
    assert!(fixture.state.get(&key).await.unwrap().is_none());
    let mut cleanup = fixture.cleanup_worker();
    for _ in 0..4 {
        cleanup.tick(BackgroundJob::PendingRepairs).await.unwrap();
    }
    assert!(fixture.state.get(&old).await.unwrap().is_some());
    fixture.clock.advance_to(Duration::from_secs(61)).unwrap();
    for _ in 0..6 {
        cleanup.tick(BackgroundJob::PendingRepairs).await.unwrap();
    }
    assert!(fixture.state.get(&old).await.unwrap().is_none());
}
