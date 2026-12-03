//! Fault-injection coverage for terminal chain history recovery.

use std::sync::Arc;

use acteon_core::{
    Action, ActionOutcome, ExecutionEventType,
    chain::{ChainConfig, ChainStepConfig, TimerStepConfig},
};
use acteon_gateway::{Gateway, GatewayBuilder};
use acteon_rules::ir::{
    expr::Expr,
    rule::{Rule, RuleAction},
};
use acteon_state::{
    KeyKind, StateKey, StateStore,
    testing::faults::{FaultStore, FaultTiming, WriteOperation},
};
use acteon_state_memory::{MemoryDistributedLock, MemoryStateStore};
use futures::poll;
use serde_json::json;

#[tokio::test]
async fn history_allocation_removes_legacy_counter_expiry() {
    let clock = Arc::new(acteon_time::ManualClock::new(
        chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
    ));
    let state = Arc::new(MemoryStateStore::with_clock(clock.clone()));
    let key = StateKey::new(
        NAMESPACE,
        TENANT,
        KeyKind::Custom("exec_history_seq".into()),
        "legacy",
    );
    state
        .set(&key, "7", Some(std::time::Duration::from_secs(1)))
        .await
        .unwrap();
    let gateway = GatewayBuilder::new()
        .clock(clock.clone())
        .state(state.clone())
        .lock(Arc::new(MemoryDistributedLock::with_clock(clock.clone())))
        .build()
        .unwrap();
    append_marker(&gateway, "legacy", "before-expiry", None).await;
    clock.advance_to(std::time::Duration::from_secs(2)).unwrap();
    append_marker(&gateway, "legacy", "after-expiry", None).await;
    let history = gateway
        .get_execution_history(NAMESPACE, TENANT, "legacy")
        .await
        .unwrap();
    assert_eq!(
        history
            .events
            .iter()
            .map(|event| event.event_id)
            .collect::<Vec<_>>(),
        [8, 9]
    );
    assert_eq!(state.get(&key).await.unwrap().as_deref(), Some("9"));
}

#[tokio::test]
async fn missing_legacy_counter_is_quarantined_instead_of_reusing_an_event_id() {
    let state = Arc::new(MemoryStateStore::new());
    let history = StateKey::new(
        NAMESPACE,
        TENANT,
        KeyKind::Custom("exec_history".into()),
        "orphan:00000007",
    );
    state.set(&history, "legacy", None).await.unwrap();
    let gateway = GatewayBuilder::new()
        .state(state.clone())
        .lock(Arc::new(MemoryDistributedLock::new()))
        .build()
        .unwrap();
    append_marker(&gateway, "orphan", "must-not-overwrite", None).await;
    assert_eq!(
        state.get(&history).await.unwrap().as_deref(),
        Some("legacy")
    );
    let exhausted = i64::MAX.to_string();
    assert_eq!(
        state
            .get(&StateKey::new(
                NAMESPACE,
                TENANT,
                KeyKind::Custom("exec_history_seq".into()),
                "orphan",
            ))
            .await
            .unwrap()
            .as_deref(),
        Some(exhausted.as_str())
    );
}

#[tokio::test]
async fn terminal_history_retention_does_not_restart_sequence_identity() {
    let clock = Arc::new(acteon_time::ManualClock::new(
        chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
    ));
    let state = Arc::new(MemoryStateStore::with_clock(clock.clone()));
    let gateway = GatewayBuilder::new()
        .clock(clock.clone())
        .state(state)
        .lock(Arc::new(MemoryDistributedLock::with_clock(clock.clone())))
        .build()
        .unwrap();
    append_marker(&gateway, "retained", "preexisting", None).await;
    append_marker(
        &gateway,
        "retained",
        "before-expiry",
        Some(std::time::Duration::from_secs(1)),
    )
    .await;
    clock.advance_to(std::time::Duration::from_secs(2)).unwrap();
    append_marker(&gateway, "retained", "after-expiry", None).await;
    let history = gateway
        .get_execution_history(NAMESPACE, TENANT, "retained")
        .await
        .unwrap();
    assert_eq!(
        history.events.len(),
        1,
        "the explicit seal hides prior untagged rows"
    );
    assert_eq!(
        history.events[0].event_id, 3,
        "expired history IDs must not be reused by later appends"
    );
}

#[tokio::test]
async fn legacy_expiry_during_allocation_preserves_the_observed_sequence_floor() {
    let clock = Arc::new(acteon_time::ManualClock::new(
        chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
    ));
    let state = Arc::new(MemoryStateStore::with_clock(clock.clone()));
    let counter_kind = KeyKind::Custom("exec_history_seq".into());
    let key = StateKey::new(NAMESPACE, TENANT, counter_kind.clone(), "expiring");
    state
        .set(&key, "7", Some(std::time::Duration::from_secs(1)))
        .await
        .unwrap();
    let faults = Arc::new(FaultStore::new(state.clone()));
    let gateway = GatewayBuilder::new()
        .clock(clock.clone())
        .state(faults.clone())
        .lock(Arc::new(MemoryDistributedLock::with_clock(clock.clone())))
        .build()
        .unwrap();
    let resume = faults
        .pause_next(
            counter_kind,
            WriteOperation::CompareAndSwap,
            FaultTiming::Before,
        )
        .unwrap();
    let mut append = Box::pin(append_marker(&gateway, "expiring", "after-expiry", None));
    assert!(poll!(&mut append).is_pending());
    clock.advance_to(std::time::Duration::from_secs(2)).unwrap();
    resume.send(()).unwrap();
    append.await;
    let history = gateway
        .get_execution_history(NAMESPACE, TENANT, "expiring")
        .await
        .unwrap();
    assert_eq!(history.events.len(), 1);
    assert_eq!(history.events[0].event_id, 8);
    assert_eq!(state.get(&key).await.unwrap().as_deref(), Some("8"));
}

#[tokio::test]
async fn uncertain_sequence_write_leaves_a_gap_without_reusing_its_identity() {
    let state = Arc::new(MemoryStateStore::new());
    let faults = Arc::new(FaultStore::new(state.clone()));
    let gateway = GatewayBuilder::new()
        .state(faults.clone())
        .lock(Arc::new(MemoryDistributedLock::new()))
        .build()
        .unwrap();
    append_marker(&gateway, "uncertain", "first", None).await;
    faults
        .fail_next(
            KeyKind::Custom("exec_history_seq".into()),
            WriteOperation::CompareAndSwap,
            FaultTiming::After,
        )
        .unwrap();
    append_marker(&gateway, "uncertain", "lost-ack", None).await;
    append_marker(&gateway, "uncertain", "later", None).await;
    let history = gateway
        .get_execution_history(NAMESPACE, TENANT, "uncertain")
        .await
        .unwrap();
    assert_eq!(
        history
            .events
            .iter()
            .map(|event| event.event_id)
            .collect::<Vec<_>>(),
        [1, 3]
    );
}

const NAMESPACE: &str = "ns";
const TENANT: &str = "tenant";

struct Fixture {
    fault: Arc<FaultStore>,
    gateway: Gateway,
}

impl Fixture {
    fn new() -> Self {
        let state = Arc::new(MemoryStateStore::new());
        let fault = Arc::new(FaultStore::new(state));
        let chain = ChainConfig::new("flow").with_step(ChainStepConfig::new_timer(
            "wait",
            TimerStepConfig {
                duration_seconds: Some(60),
                until: None,
            },
        ));
        let gateway = GatewayBuilder::new()
            .state(fault.clone())
            .lock(Arc::new(MemoryDistributedLock::new()))
            .completed_chain_ttl(std::time::Duration::from_secs(3600))
            .chain(chain)
            .rules(vec![Rule::new(
                "start",
                Expr::Bool(true),
                RuleAction::Chain {
                    chain: "flow".to_owned(),
                },
            )])
            .build()
            .unwrap();
        Self { fault, gateway }
    }

    async fn start(&self) -> String {
        let outcome = self
            .gateway
            .dispatch(
                Action::new(NAMESPACE, TENANT, "source", "start", json!({})),
                None,
            )
            .await
            .unwrap();
        let ActionOutcome::ChainStarted { chain_id, .. } = outcome else {
            panic!("chain did not start");
        };
        chain_id
    }
}

#[tokio::test]
async fn terminal_history_replays_the_receipted_event_after_a_lost_acknowledgement() {
    let fixture = Fixture::new();
    let chain_id = fixture.start().await;

    // The receipt commits but its acknowledgement is lost before the normal
    // event key is written. A later sweep must use that receipt instead of
    // allocating and appending another cancellation event.
    fixture
        .fault
        .fail_next(
            KeyKind::Custom("exec_history_terminal".into()),
            WriteOperation::CheckAndSet,
            FaultTiming::After,
        )
        .unwrap();
    fixture
        .gateway
        .cancel_chain(
            NAMESPACE,
            TENANT,
            &chain_id,
            Some("operator request".into()),
            None,
        )
        .await
        .unwrap();
    assert_eq!(fixture.fault.consumed(), 1);
    assert!(
        !fixture
            .gateway
            .get_execution_history(NAMESPACE, TENANT, &chain_id)
            .await
            .unwrap()
            .events
            .iter()
            .any(|entry| matches!(&entry.event, ExecutionEventType::ExecutionCancelled { .. }))
    );

    assert_eq!(
        fixture
            .gateway
            .reconcile_chain_terminal_histories()
            .await
            .unwrap(),
        1
    );
    let history = fixture
        .gateway
        .get_execution_history(NAMESPACE, TENANT, &chain_id)
        .await
        .unwrap();
    let cancelled: Vec<_> = history
        .events
        .iter()
        .filter(|entry| {
            matches!(
                &entry.event,
                ExecutionEventType::ExecutionCancelled { reason: Some(reason) }
                    if reason == "operator request"
            )
        })
        .collect();
    assert_eq!(cancelled.len(), 1);
    assert_eq!(
        fixture
            .gateway
            .reconcile_chain_terminal_histories()
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn terminal_history_repair_does_not_rewind_a_newer_sequence() {
    let fixture = Fixture::new();
    let chain_id = fixture.start().await;
    fixture
        .gateway
        .cancel_chain(NAMESPACE, TENANT, &chain_id, None, None)
        .await
        .unwrap();
    // First repair uses the current terminal revision; later repairs of that
    // revision must not move its sequence counter back to the receipted event.
    fixture
        .gateway
        .reconcile_chain_terminal_histories()
        .await
        .unwrap();
    append_marker(&fixture.gateway, &chain_id, "before-repair", None).await;
    fixture
        .gateway
        .reconcile_chain_terminal_histories()
        .await
        .unwrap();
    append_marker(&fixture.gateway, &chain_id, "after-repair", None).await;
    assert_markers(&fixture.gateway, &chain_id).await;
}

#[tokio::test]
async fn explicit_retention_does_not_capture_a_later_unretained_append() {
    let fixture = Fixture::new();
    let chain_id = fixture.start().await;
    let resume_event = fixture
        .fault
        .pause_next(
            KeyKind::Custom("exec_history".into()),
            WriteOperation::Set,
            FaultTiming::After,
        )
        .unwrap();
    let mut retention = Box::pin(append_marker(
        &fixture.gateway,
        &chain_id,
        "before-repair",
        Some(std::time::Duration::ZERO),
    ));
    assert!(poll!(&mut retention).is_pending());
    // The explicit intent is already durable with sequence one while its event
    // write is paused. A later ordinary append must remain outside that seal.
    append_marker(&fixture.gateway, &chain_id, "after-repair", None).await;
    resume_event.send(()).unwrap();
    retention.await;
    assert_eq!(fixture.fault.consumed(), 1);
    let history = fixture
        .gateway
        .get_execution_history(NAMESPACE, TENANT, &chain_id)
        .await
        .unwrap();
    assert_eq!(history.events.len(), 1);
    assert!(matches!(
        &history.events[0].event,
        ExecutionEventType::ExecutionStarted { name, .. } if name == "after-repair"
    ));
}

async fn append_marker(
    gateway: &Gateway,
    chain_id: &str,
    name: &str,
    ttl: Option<std::time::Duration>,
) {
    gateway
        .append_execution_history(
            NAMESPACE,
            TENANT,
            chain_id,
            ExecutionEventType::ExecutionStarted {
                name: name.into(),
                version: 1,
                input: json!({}),
            },
            ttl,
        )
        .await;
}

async fn assert_markers(gateway: &Gateway, chain_id: &str) {
    let history = gateway
        .get_execution_history(NAMESPACE, TENANT, chain_id)
        .await
        .unwrap();
    let markers: Vec<_> = history
        .events
        .iter()
        .filter_map(|entry| match &entry.event {
            ExecutionEventType::ExecutionStarted { name, .. }
                if name == "before-repair" || name == "after-repair" =>
            {
                Some((entry.event_id, name.as_str()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(markers.len(), 2, "retention must not reuse an allocated ID");
    assert!(markers[0].0 < markers[1].0);
    assert_eq!(markers[0].1, "before-repair");
    assert_eq!(markers[1].1, "after-repair");
}
