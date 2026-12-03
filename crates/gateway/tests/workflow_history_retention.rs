use std::{collections::HashMap, sync::Arc, time::Duration};

use acteon_gateway::{BackgroundJob, BackgroundProcessorBuilder, Gateway, GatewayBuilder};
use acteon_state::{
    KeyKind, StateKey, StateStore,
    testing::faults::{FaultStore, FaultTiming, WriteOperation},
};
use acteon_state_memory::{MemoryDistributedLock, MemoryStateStore};
use acteon_time::{Clock, ManualClock};
use futures::poll;
use serde_json::json;

const TTL: u64 = 7 * 24 * 3600;

fn kind(name: &str) -> KeyKind {
    KeyKind::Custom(name.into())
}

struct Fixture {
    clock: Arc<ManualClock>,
    state: Arc<MemoryStateStore>,
    fault: Arc<FaultStore>,
}

impl Fixture {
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

    fn gateway(&self) -> Gateway {
        GatewayBuilder::new()
            .clock(self.clock.clone())
            .state(self.fault.clone())
            .lock(Arc::new(MemoryDistributedLock::with_clock(
                self.clock.clone(),
            )))
            .build()
            .unwrap()
    }

    async fn start(&self, gateway: &Gateway) -> String {
        gateway
            .start_workflow("ns", "tenant", "flow", "q", json!({}), HashMap::new())
            .await
            .unwrap()
            .execution_id
    }

    async fn stored(&self, id: &str) -> Option<acteon_core::WorkflowExecution> {
        self.state
            .get(&StateKey::new("ns", "tenant", kind("workflow_exec"), id))
            .await
            .unwrap()
            .map(|raw| serde_json::from_str(&raw).unwrap())
    }
}

#[tokio::test]
async fn workflow_cannot_expire_before_history_intent_is_durable() {
    let fixture = Fixture::new();
    let gateway = fixture.gateway();
    let id = fixture.start(&gateway).await;
    fixture
        .fault
        .fail_next(
            kind("exec_history_retention"),
            WriteOperation::CheckAndSet,
            FaultTiming::Before,
        )
        .unwrap();
    gateway
        .cancel_workflow("ns", "tenant", &id, None)
        .await
        .unwrap();
    fixture
        .clock
        .advance_to(Duration::from_secs(TTL + 1))
        .unwrap();
    assert!(
        fixture.stored(&id).await.is_some(),
        "committed workflow must survive a failed cleanup handoff"
    );
    assert_eq!(fixture.fault.consumed(), 1);
    drop(gateway);
    fixture
        .gateway()
        .reconcile_workflow_discovery()
        .await
        .unwrap();
    assert!(
        fixture.stored(&id).await.is_none(),
        "recovery applies the original expired deadline"
    );
    let intents = fixture
        .state
        .scan_keys("ns", "tenant", kind("exec_history_retention"), None)
        .await
        .unwrap();
    assert_eq!(intents.len(), 1);
}

#[tokio::test]
async fn interrupted_workflow_close_recovers_after_its_original_deadline() {
    let fixture = Fixture::new();
    let gateway = fixture.gateway();
    let id = fixture.start(&gateway).await;
    let _resume = fixture
        .fault
        .pause_next(
            kind("exec_history_retention"),
            WriteOperation::CheckAndSet,
            FaultTiming::Before,
        )
        .unwrap();
    let mut cancel = Box::pin(gateway.cancel_workflow("ns", "tenant", &id, None));
    assert!(poll!(&mut cancel).is_pending());
    drop(cancel);
    let prepared = fixture.stored(&id).await.unwrap();
    assert!(!prepared.close_pending);
    let marker = prepared.history_retention.unwrap();
    assert!(!marker.applied);
    assert!(marker.high_water.is_some());
    fixture
        .clock
        .advance_to(Duration::from_secs(TTL + 1))
        .unwrap();
    assert!(fixture.stored(&id).await.is_some());
    fixture
        .gateway()
        .reconcile_workflow_discovery()
        .await
        .unwrap();
    assert!(fixture.stored(&id).await.is_none());
    let intent = fixture
        .state
        .get(&StateKey::new(
            "ns",
            "tenant",
            kind("exec_history_retention"),
            &marker.intent_id,
        ))
        .await
        .unwrap()
        .unwrap();
    let intent: serde_json::Value = serde_json::from_str(&intent).unwrap();
    assert_eq!(intent["expires_at"], json!(marker.expires_at));
    assert_eq!(intent["owner"]["kind"], json!(kind("workflow_exec")));
}

#[tokio::test]
async fn lost_workflow_intent_ack_preserves_identity_and_deadline() {
    let fixture = Fixture::new();
    let gateway = fixture.gateway();
    let id = fixture.start(&gateway).await;
    fixture
        .fault
        .fail_next(
            kind("exec_history_retention"),
            WriteOperation::CheckAndSet,
            FaultTiming::After,
        )
        .unwrap();
    gateway
        .cancel_workflow("ns", "tenant", &id, None)
        .await
        .unwrap();
    let prepared = fixture
        .stored(&id)
        .await
        .unwrap()
        .history_retention
        .unwrap();
    assert!(!prepared.applied);
    fixture.clock.advance_to(Duration::from_secs(5)).unwrap();
    for _ in 0..3 {
        fixture
            .gateway()
            .reconcile_workflow_discovery()
            .await
            .unwrap();
    }
    let applied = fixture
        .stored(&id)
        .await
        .unwrap()
        .history_retention
        .unwrap();
    assert!(applied.applied);
    assert_eq!(prepared.intent_id, applied.intent_id);
    assert_eq!(prepared.expires_at, applied.expires_at);
    assert_eq!(
        fixture
            .state
            .scan_keys("ns", "tenant", kind("exec_history_retention"), None)
            .await
            .unwrap()
            .len(),
        1
    );
    fixture
        .clock
        .advance_to(Duration::from_secs(TTL + 1))
        .unwrap();
    assert!(fixture.stored(&id).await.is_none());
}

#[tokio::test]
async fn uncertain_workflow_expiry_commit_does_not_refresh_or_duplicate_history() {
    let fixture = Fixture::new();
    let gateway = fixture.gateway();
    let id = fixture.start(&gateway).await;
    // Terminal state, close acknowledgement, and watermark precede expiry.
    fixture
        .fault
        .fail_after_matches(
            kind("workflow_exec"),
            WriteOperation::CompareAndSwap,
            FaultTiming::After,
            3,
        )
        .unwrap();
    gateway
        .cancel_workflow("ns", "tenant", &id, None)
        .await
        .unwrap();
    assert_eq!(fixture.fault.consumed(), 1);
    let marker = fixture
        .stored(&id)
        .await
        .unwrap()
        .history_retention
        .unwrap();
    assert!(marker.applied);
    let before = gateway
        .get_execution_history("ns", "tenant", &id)
        .await
        .unwrap();
    fixture.clock.advance_to(Duration::from_secs(5)).unwrap();
    fixture
        .gateway()
        .reconcile_workflow_discovery()
        .await
        .unwrap();
    assert_eq!(
        fixture
            .stored(&id)
            .await
            .unwrap()
            .history_retention
            .as_ref(),
        Some(&marker)
    );
    let after = gateway
        .get_execution_history("ns", "tenant", &id)
        .await
        .unwrap();
    assert_eq!(before.events.len(), after.events.len());
    assert_eq!(
        after
            .events
            .iter()
            .filter(|event| matches!(
                event.event,
                acteon_core::ExecutionEventType::ExecutionCancelled { .. }
            ))
            .count(),
        1
    );
}

#[tokio::test]
async fn workflow_cleanup_survives_owner_expiry_and_preserves_newer_sequences() {
    let fixture = Fixture::new();
    let gateway = Arc::new(fixture.gateway());
    let id = fixture.start(&gateway).await;
    gateway
        .cancel_workflow("ns", "tenant", &id, None)
        .await
        .unwrap();
    let marker = fixture
        .stored(&id)
        .await
        .unwrap()
        .history_retention
        .unwrap();
    let old = StateKey::new(
        "ns",
        "tenant",
        kind("exec_history"),
        format!("{id}:00000001"),
    );
    let newer = StateKey::new(
        "ns",
        "tenant",
        kind("exec_history"),
        format!("{id}:00000099"),
    );
    assert!(marker.high_water.unwrap() < 99);
    // A TTL rewrite or delayed append may leave an old row without native TTL.
    fixture
        .state
        .set(&old, "old without TTL", None)
        .await
        .unwrap();
    fixture.state.set(&newer, "newer", None).await.unwrap();
    fixture
        .clock
        .advance_to(Duration::from_secs(TTL + 1))
        .unwrap();
    assert!(fixture.stored(&id).await.is_none());
    let (mut worker, _shutdown) = BackgroundProcessorBuilder::new()
        .clock(fixture.clock.clone())
        .state(fixture.fault.clone())
        .group_manager(gateway.group_manager())
        .metrics(gateway.metrics_arc())
        .gateway(gateway)
        .build()
        .unwrap();
    for _ in 0..8 {
        worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
    }
    assert!(fixture.state.get(&old).await.unwrap().is_none());
    assert_eq!(
        fixture.state.get(&newer).await.unwrap().as_deref(),
        Some("newer")
    );
}

#[tokio::test]
async fn legacy_workflow_adoption_sets_one_deadline_without_refreshing_each_audit() {
    let fixture = Fixture::new();
    let gateway = fixture.gateway();
    let id = fixture.start(&gateway).await;
    let key = StateKey::new("ns", "tenant", kind("workflow_exec"), &id);
    let mut legacy = fixture.stored(&id).await.unwrap();
    legacy.status = acteon_core::WorkflowStatus::Completed;
    legacy.current_task_id = None;
    legacy.close_pending = false;
    let raw = serde_json::to_value(&legacy).unwrap();
    assert!(raw.get("history_retention").is_none());
    fixture
        .state
        .set(&key, &raw.to_string(), Some(Duration::from_secs(20)))
        .await
        .unwrap();
    gateway.reconcile_workflow_discovery().await.unwrap();
    let marker = fixture
        .stored(&id)
        .await
        .unwrap()
        .history_retention
        .unwrap();
    assert!(marker.applied);
    assert_eq!(
        marker.expires_at,
        fixture.clock.now() + chrono::Duration::seconds(i64::try_from(TTL).unwrap())
    );
    fixture.clock.advance_to(Duration::from_secs(21)).unwrap();
    gateway.reconcile_workflow_discovery().await.unwrap();
    assert_eq!(
        fixture
            .stored(&id)
            .await
            .unwrap()
            .history_retention
            .as_ref(),
        Some(&marker)
    );
    fixture
        .clock
        .advance_to(Duration::from_secs(TTL + 1))
        .unwrap();
    assert!(fixture.stored(&id).await.is_none());
}

#[tokio::test]
async fn workflow_cleanup_rechecks_active_and_pending_close_owners() {
    for (status, close_pending) in [
        (acteon_core::WorkflowStatus::Running, false),
        (acteon_core::WorkflowStatus::Cancelled, true),
    ] {
        let fixture = Fixture::new();
        let gateway = Arc::new(fixture.gateway());
        let id = fixture.start(&gateway).await;
        let owner = StateKey::new("ns", "tenant", kind("workflow_exec"), &id);
        let mut execution = fixture.stored(&id).await.unwrap();
        execution.status = status;
        execution.close_pending = close_pending;
        execution.history_retention = Some(acteon_core::execution_history::HistoryRetention {
            intent_id: "stale-intent".into(),
            expires_at: fixture.clock.now(),
            high_water: Some(1),
            applied: true,
        });
        fixture
            .state
            .set(&owner, &serde_json::to_string(&execution).unwrap(), None)
            .await
            .unwrap();
        let intent = StateKey::new(
            "ns",
            "tenant",
            kind("exec_history_retention"),
            "stale-intent",
        );
        fixture
            .state
            .set(
                &intent,
                &json!({"owner":owner,"intent_id":intent.id,
            "expires_at":fixture.clock.now(),"high_water":1})
                .to_string(),
                None,
            )
            .await
            .unwrap();
        fixture
            .state
            .index_timeout(&intent, fixture.clock.now().timestamp_millis())
            .await
            .unwrap();
        let (mut worker, _shutdown) = BackgroundProcessorBuilder::new()
            .clock(fixture.clock.clone())
            .state(fixture.fault.clone())
            .group_manager(gateway.group_manager())
            .metrics(gateway.metrics_arc())
            .gateway(gateway)
            .build()
            .unwrap();
        for _ in 0..4 {
            worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
        }
        assert!(
            fixture
                .state
                .get(&StateKey::new(
                    "ns",
                    "tenant",
                    kind("exec_history"),
                    format!("{id}:00000001")
                ))
                .await
                .unwrap()
                .is_some()
        );
    }
}
