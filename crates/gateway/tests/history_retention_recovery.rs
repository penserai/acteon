use std::{collections::HashMap, sync::Arc, time::Duration};

use acteon_core::{Action, ActionOutcome, ChainConfig, ChainStepConfig, TimerStepConfig};
use acteon_gateway::{
    BackgroundConfig, BackgroundJob, BackgroundProcessor, BackgroundProcessorBuilder, Gateway,
    GatewayBuilder, GatewayMetrics, GroupManager,
};
use acteon_rules::ir::{
    expr::Expr,
    rule::{Rule, RuleAction},
};
use acteon_state::{
    KeyKind, StateKey, StateStore,
    scan::ScanBudget,
    testing::faults::{FaultStore, FaultTiming, ReadOperation, WriteOperation},
};
use acteon_state_memory::{MemoryDistributedLock, MemoryStateStore};
use acteon_time::{Clock, ManualClock};
use futures::poll;
use serde_json::json;

struct Fixture {
    clock: Arc<ManualClock>,
    state: Arc<MemoryStateStore>,
    fault: Arc<FaultStore>,
    gateway: Arc<Gateway>,
}

impl Fixture {
    fn new() -> Self {
        let clock = Arc::new(ManualClock::new(
            chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
        ));
        let state = Arc::new(MemoryStateStore::with_clock(clock.clone()));
        let fault = Arc::new(FaultStore::new(state.clone()));
        let gateway = GatewayBuilder::new()
            .clock(clock.clone())
            .state(fault.clone())
            .lock(Arc::new(MemoryDistributedLock::with_clock(clock.clone())))
            .completed_chain_ttl(Duration::from_secs(10))
            .chain(
                ChainConfig::new("flow").with_step(ChainStepConfig::new_timer(
                    "wait",
                    TimerStepConfig {
                        duration_seconds: Some(60),
                        until: None,
                    },
                )),
            )
            .rules(vec![Rule::new(
                "start",
                Expr::Bool(true),
                RuleAction::Chain {
                    chain: "flow".into(),
                },
            )])
            .build()
            .unwrap();
        Self {
            clock,
            state,
            fault,
            gateway: Arc::new(gateway),
        }
    }

    async fn start(&self) -> String {
        let ActionOutcome::ChainStarted { chain_id, .. } = self
            .gateway
            .dispatch(
                Action::new("ns", "tenant", "source", "start", json!({})),
                None,
            )
            .await
            .unwrap()
        else {
            panic!("chain expected")
        };
        chain_id
    }

    fn worker_builder(&self, records: usize) -> BackgroundProcessorBuilder {
        BackgroundProcessorBuilder::new()
            .clock(self.clock.clone())
            .state(self.fault.clone())
            .gateway(self.gateway.clone())
            .group_manager(Arc::new(GroupManager::with_clock(self.clock.clone())))
            .metrics(Arc::new(GatewayMetrics::default()))
            .config(BackgroundConfig {
                recovery_budget: ScanBudget {
                    max_records: records,
                    max_pages: 1,
                    page_size: records,
                    max_duration: Duration::from_millis(50),
                },
                ..Default::default()
            })
    }

    fn worker(&self, records: usize) -> BackgroundProcessor {
        self.worker_builder(records).build().unwrap().0
    }

    async fn seed_cleanup(&self, execution: &str, count: u64) -> StateKey {
        let key = StateKey::new(
            "ns",
            "tenant",
            KeyKind::Custom("exec_history_retention".into()),
            format!("intent-{execution}"),
        );
        for sequence in 1..=count {
            self.state
                .set(
                    &StateKey::new(
                        "ns",
                        "tenant",
                        KeyKind::Custom("exec_history".into()),
                        format!("{execution}:{sequence:08}"),
                    ),
                    "history",
                    None,
                )
                .await
                .unwrap();
        }
        let intent = json!({"owner": StateKey::new("ns", "tenant", KeyKind::Chain, execution),
            "intent_id": key.id, "expires_at": self.clock.now(), "high_water": count});
        self.state
            .set(&key, &intent.to_string(), None)
            .await
            .unwrap();
        self.state
            .index_timeout(&key, self.clock.now().timestamp_millis())
            .await
            .unwrap();
        key
    }

    async fn remaining(&self, execution: &str) -> usize {
        self.state
            .scan_keys(
                "ns",
                "tenant",
                KeyKind::Custom("exec_history".into()),
                Some(&format!("{execution}:")),
            )
            .await
            .unwrap()
            .len()
    }
}

#[tokio::test]
async fn crash_before_owner_directory_prevents_native_expiry_until_recovery() {
    let fixture = Fixture::new();
    let id = fixture.start().await;
    let _resume = fixture
        .fault
        .pause_next(
            KeyKind::Custom("exec_history_owner".into()),
            WriteOperation::CheckAndSet,
            FaultTiming::Before,
        )
        .unwrap();
    let mut cancel = Box::pin(
        fixture
            .gateway
            .cancel_chain("ns", "tenant", &id, None, None),
    );
    assert!(poll!(&mut cancel).is_pending());
    drop(cancel);
    assert_eq!(fixture.fault.consumed(), 1);
    fixture.clock.advance_to(Duration::from_secs(11)).unwrap();
    let key = StateKey::new("ns", "tenant", KeyKind::Chain, &id);
    let raw = fixture.state.get(&key).await.unwrap().unwrap();
    let owner: acteon_core::ChainState = serde_json::from_str(&raw).unwrap();
    assert!(!owner.history_retention.unwrap().applied);
    fixture
        .gateway
        .reconcile_chain_terminal_histories()
        .await
        .unwrap();
    assert!(fixture.state.get(&key).await.unwrap().is_none());
    assert!(
        fixture
            .state
            .get(&StateKey::new(
                "ns",
                "tenant",
                KeyKind::Custom("exec_history_owner".into()),
                &id,
            ))
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn legacy_owner_directory_is_upgraded_with_native_intent_identity() {
    let fixture = Fixture::new();
    let id = fixture.start().await;
    let owner = StateKey::new("ns", "tenant", KeyKind::Chain, &id);
    let directory = StateKey::new(
        "ns",
        "tenant",
        KeyKind::Custom("exec_history_owner".into()),
        &id,
    );
    fixture
        .state
        .set(&directory, &serde_json::to_string(&owner).unwrap(), None)
        .await
        .unwrap();
    fixture
        .gateway
        .cancel_chain("ns", "tenant", &id, None, None)
        .await
        .unwrap();
    let value: serde_json::Value =
        serde_json::from_str(&fixture.state.get(&directory).await.unwrap().unwrap()).unwrap();
    assert_eq!(value["owner"], serde_json::to_value(owner).unwrap());
    assert!(value["intent_id"].as_str().is_some_and(|id| !id.is_empty()));
    fixture.clock.advance_to(Duration::from_secs(11)).unwrap();
    assert!(
        fixture
            .gateway
            .get_execution_history("ns", "tenant", &id)
            .await
            .unwrap()
            .events
            .is_empty()
    );
}

#[tokio::test]
async fn terminal_legacy_history_without_a_counter_is_safely_adopted_and_reclaimed() {
    let fixture = Fixture::new();
    let id = fixture.start().await;
    let counter = StateKey::new(
        "ns",
        "tenant",
        KeyKind::Custom("exec_history_seq".into()),
        &id,
    );
    fixture.state.delete(&counter).await.unwrap();
    fixture
        .gateway
        .cancel_chain("ns", "tenant", &id, None, None)
        .await
        .unwrap();
    let owner = fixture
        .gateway
        .get_chain_status("ns", "tenant", &id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        owner.history_retention.unwrap().high_water,
        Some(i64::MAX as u64)
    );
    let exhausted = i64::MAX.to_string();
    assert_eq!(
        fixture.state.get(&counter).await.unwrap().as_deref(),
        Some(exhausted.as_str())
    );
    fixture.clock.advance_to(Duration::from_secs(11)).unwrap();
    assert!(
        fixture
            .gateway
            .get_execution_history("ns", "tenant", &id)
            .await
            .unwrap()
            .events
            .is_empty()
    );
    let mut worker = fixture.worker(3);
    for _ in 0..12 {
        worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
    }
    assert_eq!(fixture.remaining(&id).await, 0);
}

#[tokio::test]
async fn explicit_append_ttl_cannot_expire_receipt_owned_chain_history() {
    let fixture = Fixture::new();
    let id = fixture.start().await;
    let key = StateKey::new("ns", "tenant", KeyKind::Chain, &id);
    let raw = fixture.state.get(&key).await.unwrap().unwrap();
    let mut owner: acteon_core::ChainState = serde_json::from_str(&raw).unwrap();
    owner.dispatch_receipt_id = Some("receipt".into());
    fixture
        .state
        .set(&key, &serde_json::to_string(&owner).unwrap(), None)
        .await
        .unwrap();
    let before = fixture.remaining(&id).await;
    fixture
        .gateway
        .append_execution_history(
            "ns",
            "tenant",
            &id,
            acteon_core::ExecutionEventType::SearchAttributesUpserted {
                attributes: HashMap::new(),
            },
            Some(Duration::from_secs(1)),
        )
        .await;
    fixture.clock.advance_to(Duration::from_secs(2)).unwrap();
    assert_eq!(fixture.remaining(&id).await, before + 1);
}

#[tokio::test]
async fn explicit_history_ttl_is_reclaimed_without_waiting_for_an_active_owner() {
    let fixture = Fixture::new();
    let id = fixture.start().await;
    fixture
        .gateway
        .append_execution_history(
            "ns",
            "tenant",
            &id,
            acteon_core::ExecutionEventType::SearchAttributesUpserted {
                attributes: HashMap::new(),
            },
            Some(Duration::from_secs(10)),
        )
        .await;
    let intents = fixture
        .state
        .scan_keys(
            "ns",
            "tenant",
            KeyKind::Custom("exec_history_retention".into()),
            None,
        )
        .await
        .unwrap();
    assert_eq!(intents.len(), 1);
    let intent: serde_json::Value = serde_json::from_str(&intents[0].1).unwrap();
    assert_eq!(intent["explicit"], true);
    fixture.clock.advance_to(Duration::from_secs(11)).unwrap();
    assert!(
        fixture
            .gateway
            .get_execution_history("ns", "tenant", &id)
            .await
            .unwrap()
            .events
            .is_empty()
    );
    let mut worker = fixture.worker(3);
    for _ in 0..12 {
        worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
    }
    assert_eq!(fixture.remaining(&id).await, 0);
    assert!(
        fixture
            .state
            .get(&StateKey::new("ns", "tenant", KeyKind::Chain, &id))
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn append_after_the_native_seal_expires_with_its_owner() {
    let fixture = Fixture::new();
    let id = fixture.start().await;
    fixture
        .gateway
        .cancel_chain("ns", "tenant", &id, None, None)
        .await
        .unwrap();
    fixture
        .gateway
        .append_execution_history(
            "ns",
            "tenant",
            &id,
            acteon_core::ExecutionEventType::SearchAttributesUpserted {
                attributes: HashMap::new(),
            },
            None,
        )
        .await;
    fixture.clock.advance_to(Duration::from_secs(11)).unwrap();
    assert!(
        fixture
            .gateway
            .get_execution_history("ns", "tenant", &id)
            .await
            .unwrap()
            .events
            .is_empty(),
        "post-seal history must not become immortal"
    );
    let mut worker = fixture.worker(3);
    for _ in 0..12 {
        worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
    }
    assert_eq!(fixture.remaining(&id).await, 0);
}

#[tokio::test]
async fn append_delayed_past_native_expiry_is_hidden_and_reclaimed() {
    let fixture = Fixture::new();
    let id = fixture.start().await;
    fixture
        .gateway
        .cancel_chain("ns", "tenant", &id, None, None)
        .await
        .unwrap();
    let resume = fixture
        .fault
        .pause_next(
            KeyKind::Custom("exec_history".into()),
            WriteOperation::Set,
            FaultTiming::Before,
        )
        .unwrap();
    let mut append = Box::pin(fixture.gateway.append_execution_history(
        "ns",
        "tenant",
        &id,
        acteon_core::ExecutionEventType::SearchAttributesUpserted {
            attributes: HashMap::new(),
        },
        None,
    ));
    assert!(poll!(&mut append).is_pending());
    fixture.clock.advance_to(Duration::from_secs(11)).unwrap();
    // The original cleanup finishes before this writer resumes. Its audit must
    // discover explicit membership even though the event is beyond the seal.
    let mut worker = fixture.worker(3);
    for _ in 0..12 {
        worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
    }
    let intents = fixture
        .state
        .scan_keys(
            "ns",
            "tenant",
            KeyKind::Custom("exec_history_retention".into()),
            None,
        )
        .await
        .unwrap();
    assert_eq!(intents.len(), 1);
    let intent: serde_json::Value = serde_json::from_str(&intents[0].1).unwrap();
    assert_eq!(intent["completed"], true);
    resume.send(()).unwrap();
    append.await;
    assert!(
        fixture
            .gateway
            .get_execution_history("ns", "tenant", &id)
            .await
            .unwrap()
            .events
            .is_empty()
    );
    for _ in 0..12 {
        worker.tick(BackgroundJob::Cleanup).await.unwrap();
        worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
    }
    assert_eq!(fixture.remaining(&id).await, 0);
}

#[tokio::test]
async fn an_append_after_canonical_expiry_cannot_recreate_history() {
    let fixture = Fixture::new();
    let id = fixture.start().await;
    fixture
        .gateway
        .cancel_chain("ns", "tenant", &id, None, None)
        .await
        .unwrap();
    fixture.clock.advance_to(Duration::from_secs(11)).unwrap();
    let before = fixture.remaining(&id).await;
    fixture
        .gateway
        .append_execution_history(
            "ns",
            "tenant",
            &id,
            acteon_core::ExecutionEventType::SearchAttributesUpserted {
                attributes: HashMap::new(),
            },
            None,
        )
        .await;
    assert_eq!(fixture.remaining(&id).await, before);
    assert!(
        fixture
            .gateway
            .get_execution_history("ns", "tenant", &id)
            .await
            .unwrap()
            .events
            .is_empty()
    );
}

#[tokio::test]
async fn tagged_history_follows_an_explicit_native_deadline_extension() {
    let fixture = Fixture::new();
    let id = fixture.start().await;
    fixture
        .gateway
        .cancel_chain("ns", "tenant", &id, None, None)
        .await
        .unwrap();
    fixture
        .gateway
        .append_execution_history(
            "ns",
            "tenant",
            &id,
            acteon_core::ExecutionEventType::SearchAttributesUpserted {
                attributes: HashMap::new(),
            },
            None,
        )
        .await;
    let key = StateKey::new("ns", "tenant", KeyKind::Chain, &id);
    let raw = fixture.state.get(&key).await.unwrap().unwrap();
    let before: acteon_core::ChainState = serde_json::from_str(&raw).unwrap();
    fixture.clock.advance_to(Duration::from_secs(5)).unwrap();
    fixture
        .gateway
        .upsert_search_attributes(
            "ns",
            "tenant",
            &id,
            std::collections::HashMap::from([("extended".into(), json!(true))]),
        )
        .await
        .unwrap();
    let after = fixture
        .gateway
        .get_chain_status("ns", "tenant", &id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        before.history_retention.as_ref().unwrap().intent_id,
        after.history_retention.as_ref().unwrap().intent_id
    );
    fixture.clock.advance_to(Duration::from_secs(11)).unwrap();
    let history = fixture
        .gateway
        .get_execution_history("ns", "tenant", &id)
        .await
        .unwrap();
    assert!(history.events.iter().any(|entry| matches!(
        entry.event,
        acteon_core::ExecutionEventType::SearchAttributesUpserted { .. }
    )));
    assert!(history.events.iter().all(|entry| {
        serde_json::to_value(entry)
            .unwrap()
            .get("__acteon_history_retention")
            .is_none()
    }));
    fixture.clock.advance_to(Duration::from_secs(16)).unwrap();
    assert!(
        fixture
            .gateway
            .get_execution_history("ns", "tenant", &id)
            .await
            .unwrap()
            .events
            .is_empty()
    );
}

#[tokio::test]
async fn another_membership_or_malformed_metadata_cannot_be_deleted_by_a_numeric_seal() {
    let fixture = Fixture::new();
    let intent = fixture.seed_cleanup("isolated", 1).await;
    let history = StateKey::new(
        "ns",
        "tenant",
        KeyKind::Custom("exec_history".into()),
        "isolated:00000001",
    );
    let foreign = json!({"event_id":1,"timestamp":fixture.clock.now(),"event_type":"search_attributes_upserted","attributes":{},
        "__acteon_history_retention":{"owner":StateKey::new("ns", "other-tenant", KeyKind::Chain, "isolated"),"intent_id":intent.id}});
    fixture
        .state
        .set(&history, &foreign.to_string(), None)
        .await
        .unwrap();
    let mut worker = fixture.worker(3);
    for _ in 0..4 {
        worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
    }
    assert!(fixture.state.get(&history).await.unwrap().is_some());
    assert!(
        fixture
            .gateway
            .get_execution_history("ns", "tenant", "isolated")
            .await
            .is_err()
    );
    let mut malformed = foreign;
    malformed["__acteon_history_retention"] = json!({"owner":"invalid"});
    fixture
        .state
        .set(&history, &malformed.to_string(), None)
        .await
        .unwrap();
    for _ in 0..8 {
        worker.tick(BackgroundJob::Cleanup).await.unwrap();
        worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
    }
    assert!(fixture.state.get(&history).await.unwrap().is_some());
}

#[tokio::test]
async fn terminal_state_cannot_expire_before_history_cleanup_intent_is_durable() {
    let fixture = Fixture::new();
    let id = fixture.start().await;
    let _resume = fixture
        .fault
        .pause_next(
            KeyKind::Custom("exec_history_retention".into()),
            WriteOperation::CheckAndSet,
            FaultTiming::Before,
        )
        .unwrap();
    let mut cancel = Box::pin(
        fixture
            .gateway
            .cancel_chain("ns", "tenant", &id, None, None),
    );
    assert!(poll!(&mut cancel).is_pending());
    // Simulate a crash after the terminal commit and before the intent write.
    drop(cancel);
    fixture.clock.advance_to(Duration::from_secs(11)).unwrap();
    assert!(
        fixture
            .gateway
            .get_chain_status("ns", "tenant", &id)
            .await
            .unwrap()
            .is_some(),
        "a committed terminal record must remain recoverable when intent preparation fails"
    );
    assert_eq!(fixture.fault.consumed(), 1);
    fixture
        .gateway
        .reconcile_chain_terminal_histories()
        .await
        .unwrap();
    let intents = fixture
        .state
        .scan_keys(
            "ns",
            "tenant",
            KeyKind::Custom("exec_history_retention".into()),
            None,
        )
        .await
        .unwrap();
    assert_eq!(intents.len(), 1);
    assert!(
        fixture
            .gateway
            .get_chain_status("ns", "tenant", &id)
            .await
            .unwrap()
            .is_none(),
        "recovery applies the original absolute deadline after intent persistence"
    );
}

#[tokio::test]
async fn lost_intent_acknowledgement_preserves_one_intent_and_original_deadline() {
    let fixture = Fixture::new();
    let id = fixture.start().await;
    let _resume = fixture
        .fault
        .pause_next(
            KeyKind::Custom("exec_history_retention".into()),
            WriteOperation::CheckAndSet,
            FaultTiming::After,
        )
        .unwrap();
    let mut cancel = Box::pin(
        fixture
            .gateway
            .cancel_chain("ns", "tenant", &id, None, None),
    );
    assert!(poll!(&mut cancel).is_pending());
    drop(cancel);
    let before = fixture
        .gateway
        .get_chain_status("ns", "tenant", &id)
        .await
        .unwrap()
        .unwrap();
    let marker = before.history_retention.unwrap();
    assert!(!marker.applied);
    fixture.clock.advance_to(Duration::from_secs(5)).unwrap();
    fixture
        .gateway
        .reconcile_chain_terminal_histories()
        .await
        .unwrap();
    let after = fixture
        .gateway
        .get_chain_status("ns", "tenant", &id)
        .await
        .unwrap()
        .unwrap();
    let applied = after.history_retention.unwrap();
    assert!(applied.applied);
    assert_eq!(marker.intent_id, applied.intent_id);
    assert_eq!(marker.expires_at, applied.expires_at);
    fixture.clock.advance_to(Duration::from_secs(11)).unwrap();
    assert!(
        fixture
            .gateway
            .get_chain_status("ns", "tenant", &id)
            .await
            .unwrap()
            .is_none()
    );
    let intents = fixture
        .state
        .scan_keys(
            "ns",
            "tenant",
            KeyKind::Custom("exec_history_retention".into()),
            None,
        )
        .await
        .unwrap();
    assert_eq!(intents.len(), 1);
}

#[tokio::test]
async fn uncertain_expiry_commit_does_not_duplicate_terminal_history() {
    let fixture = Fixture::new();
    let id = fixture.start().await;
    fixture
        .fault
        .fail_after_matches(
            KeyKind::Chain,
            WriteOperation::CompareAndSwap,
            FaultTiming::After,
            2,
        )
        .unwrap();
    fixture
        .gateway
        .cancel_chain("ns", "tenant", &id, None, None)
        .await
        .unwrap();
    for _ in 0..3 {
        fixture
            .gateway
            .reconcile_chain_terminal_histories()
            .await
            .unwrap();
    }
    let chain = fixture
        .gateway
        .get_chain_status("ns", "tenant", &id)
        .await
        .unwrap()
        .unwrap();
    assert!(chain.history_retention.unwrap().applied);
    let history = fixture
        .gateway
        .get_execution_history("ns", "tenant", &id)
        .await
        .unwrap();
    assert_eq!(
        history
            .events
            .iter()
            .filter(|entry| matches!(
                entry.event,
                acteon_core::ExecutionEventType::ExecutionCancelled { .. }
            ))
            .count(),
        1
    );
    assert_eq!(fixture.fault.consumed(), 1);
}

#[tokio::test]
async fn intent_failure_does_not_report_a_committed_cancellation_as_rolled_back() {
    let fixture = Fixture::new();
    let id = fixture.start().await;
    fixture
        .fault
        .fail_next(
            KeyKind::Custom("exec_history_retention".into()),
            WriteOperation::CheckAndSet,
            FaultTiming::Before,
        )
        .unwrap();
    let cancelled = fixture
        .gateway
        .cancel_chain("ns", "tenant", &id, None, None)
        .await
        .unwrap();
    assert_eq!(cancelled.status, acteon_core::ChainStatus::Cancelled);
    assert_eq!(fixture.fault.consumed(), 1);
    // The later cancellation-notification claim can also repair the handoff.
    fixture
        .gateway
        .reconcile_chain_terminal_histories()
        .await
        .unwrap();
    assert!(
        fixture
            .gateway
            .get_chain_status("ns", "tenant", &id)
            .await
            .unwrap()
            .unwrap()
            .history_retention
            .unwrap()
            .applied
    );
}

#[tokio::test]
async fn explicit_terminal_updates_extend_retention_without_changing_receipt_identity() {
    let fixture = Fixture::new();
    let id = fixture.start().await;
    fixture
        .gateway
        .cancel_chain("ns", "tenant", &id, None, None)
        .await
        .unwrap();
    let old = fixture
        .gateway
        .get_chain_status("ns", "tenant", &id)
        .await
        .unwrap()
        .unwrap()
        .history_retention
        .unwrap();
    fixture.clock.advance_to(Duration::from_secs(5)).unwrap();
    fixture
        .gateway
        .upsert_search_attributes(
            "ns",
            "tenant",
            &id,
            std::collections::HashMap::from([("tag".into(), json!("changed"))]),
        )
        .await
        .unwrap();
    let updated = fixture
        .gateway
        .get_chain_status("ns", "tenant", &id)
        .await
        .unwrap()
        .unwrap()
        .history_retention
        .unwrap();
    assert!(updated.applied);
    assert_eq!(old.intent_id, updated.intent_id);
    assert_eq!(
        updated.expires_at - old.expires_at,
        chrono::Duration::seconds(5)
    );
    fixture.clock.advance_to(Duration::from_secs(11)).unwrap();
    assert!(
        fixture
            .gateway
            .get_chain_status("ns", "tenant", &id)
            .await
            .unwrap()
            .is_some()
    );
    fixture.clock.advance_to(Duration::from_secs(16)).unwrap();
    assert!(
        fixture
            .gateway
            .get_chain_status("ns", "tenant", &id)
            .await
            .unwrap()
            .is_none()
    );
    let intents = fixture
        .state
        .scan_keys(
            "ns",
            "tenant",
            KeyKind::Custom("exec_history_retention".into()),
            None,
        )
        .await
        .unwrap();
    assert_eq!(intents.len(), 1);
    let stored: serde_json::Value = serde_json::from_str(&intents[0].1).unwrap();
    assert_eq!(
        stored["expires_at"],
        serde_json::to_value(updated.expires_at).unwrap()
    );
}

#[tokio::test]
async fn a_reset_fences_an_older_paused_expiry_handoff() {
    let fixture = Fixture::new();
    let id = fixture.start().await;
    Box::pin(fixture.gateway.advance_chain("ns", "tenant", &id))
        .await
        .unwrap();
    let resume_intent = fixture
        .fault
        .pause_next(
            KeyKind::Custom("exec_history_retention".into()),
            WriteOperation::CheckAndSet,
            FaultTiming::After,
        )
        .unwrap();
    let mut cancel = Box::pin(
        fixture
            .gateway
            .cancel_chain("ns", "tenant", &id, None, None),
    );
    assert!(poll!(&mut cancel).is_pending());
    let resume_expiry = fixture
        .fault
        .pause_next(
            KeyKind::Chain,
            WriteOperation::CompareAndSwap,
            FaultTiming::Before,
        )
        .unwrap();
    resume_intent.send(()).unwrap();
    assert!(poll!(&mut cancel).is_pending());
    // A second replica can acquire the execution lock after the old lease.
    fixture.clock.advance_to(Duration::from_secs(31)).unwrap();
    let reset = fixture
        .gateway
        .reset_execution("ns", "tenant", &id, "wait", None)
        .await
        .unwrap();
    assert!(reset.status.is_active());
    assert!(reset.history_retention.is_none());
    resume_expiry.send(()).unwrap();
    let _ = cancel.await;
    fixture.clock.advance_to(Duration::from_secs(42)).unwrap();
    let current = fixture
        .gateway
        .get_chain_status("ns", "tenant", &id)
        .await
        .unwrap()
        .unwrap();
    assert!(current.status.is_active());
    assert!(current.history_retention.is_none());
    let intents = fixture
        .state
        .scan_keys(
            "ns",
            "tenant",
            KeyKind::Custom("exec_history_retention".into()),
            None,
        )
        .await
        .unwrap();
    assert_eq!(intents.len(), 1);
    let intent: serde_json::Value = serde_json::from_str(&intents[0].1).unwrap();
    let history = fixture
        .gateway
        .get_execution_history("ns", "tenant", &id)
        .await
        .unwrap();
    assert!(
        history
            .events
            .iter()
            .any(|event| event.event_id > intent["high_water"].as_u64().unwrap()),
        "reset history must be outside the older cleanup watermark"
    );
}

#[tokio::test]
async fn bounded_cleanup_resumes_persisted_pages_after_worker_restart() {
    let fixture = Fixture::new();
    let intent_key = fixture.seed_cleanup("gone", 7).await;
    let newer = StateKey::new(
        "ns",
        "tenant",
        KeyKind::Custom("exec_history".into()),
        "gone:00000099",
    );
    let other_tenant = StateKey::new(
        "ns",
        "other",
        KeyKind::Custom("exec_history".into()),
        "gone:00000001",
    );
    fixture.state.set(&newer, "newer", None).await.unwrap();
    fixture
        .state
        .set(&other_tenant, "other", None)
        .await
        .unwrap();
    let mut worker = fixture.worker(3);
    worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
    assert_eq!(
        fixture.remaining("gone").await,
        8,
        "discovery has its own bounded turn"
    );
    worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
    assert_eq!(fixture.remaining("gone").await, 5);
    drop(worker);
    let mut worker = fixture.worker(3);
    for _ in 0..12 {
        let before = fixture.remaining("gone").await;
        worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
        assert!(before - fixture.remaining("gone").await <= 3);
    }
    assert_eq!(fixture.remaining("gone").await, 1);
    assert_eq!(
        fixture.state.get(&newer).await.unwrap().as_deref(),
        Some("newer")
    );
    assert_eq!(
        fixture.state.get(&other_tenant).await.unwrap().as_deref(),
        Some("other")
    );
    let intent: serde_json::Value =
        serde_json::from_str(&fixture.state.get(&intent_key).await.unwrap().unwrap()).unwrap();
    assert_eq!(intent["completed"], true);
    assert_eq!(
        fixture
            .state
            .get_expired_timeouts(fixture.clock.now().timestamp_millis())
            .await
            .unwrap(),
        Vec::<String>::new()
    );
}

#[tokio::test]
async fn independent_intent_audit_repairs_a_lost_due_hint() {
    let fixture = Fixture::new();
    let key = fixture.seed_cleanup("unindexed", 3).await;
    fixture.state.remove_timeout_index(&key).await.unwrap();
    let mut worker = fixture.worker(3);
    for _ in 0..3 {
        worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
    }
    assert_eq!(fixture.remaining("unindexed").await, 3);
    worker.tick(BackgroundJob::Cleanup).await.unwrap();
    for _ in 0..4 {
        worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
    }
    assert_eq!(fixture.remaining("unindexed").await, 0);
}

#[tokio::test]
async fn failed_history_delete_preserves_the_page_and_does_not_suppress_other_rows() {
    let fixture = Fixture::new();
    let key = fixture.seed_cleanup("retry", 3).await;
    let mut worker = fixture.worker(3);
    worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
    fixture
        .fault
        .fail_next(
            KeyKind::Custom("exec_history".into()),
            WriteOperation::CompareAndDelete,
            FaultTiming::Before,
        )
        .unwrap();
    assert!(worker.tick(BackgroundJob::PendingRepairs).await.is_err());
    assert_eq!(fixture.remaining("retry").await, 1);
    let intent: serde_json::Value =
        serde_json::from_str(&fixture.state.get(&key).await.unwrap().unwrap()).unwrap();
    assert_eq!(intent["pending"].as_array().unwrap().len(), 1);
    let mut restarted = fixture.worker(3);
    for _ in 0..4 {
        restarted.tick(BackgroundJob::PendingRepairs).await.unwrap();
    }
    assert_eq!(fixture.remaining("retry").await, 0);
}

#[tokio::test(start_paused = true)]
async fn history_cleanup_deadline_finishes_one_admitted_delete_and_persists_the_remainder() {
    let fixture = Fixture::new();
    fixture.seed_cleanup("deadline", 3).await;
    let mut worker = fixture.worker(3);
    worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
    let (reached, resume) = fixture
        .fault
        .pause_next_read(
            KeyKind::Custom("exec_history".into()),
            ReadOperation::GetVersioned,
            FaultTiming::After,
        )
        .unwrap();
    let mut tick = Box::pin(worker.tick(BackgroundJob::PendingRepairs));
    assert!(poll!(&mut tick).is_pending());
    reached.await.unwrap();
    tokio::time::advance(Duration::from_millis(60)).await;
    resume.send(()).unwrap();
    tick.await.unwrap();
    assert_eq!(fixture.remaining("deadline").await, 2);
    for _ in 0..4 {
        worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
    }
    assert_eq!(fixture.remaining("deadline").await, 0);
}

#[tokio::test]
async fn shutdown_keeps_the_unadmitted_history_page_remainder_durable() {
    let fixture = Fixture::new();
    fixture.seed_cleanup("shutdown", 3).await;
    let (mut worker, shutdown) = fixture.worker_builder(3).build().unwrap();
    worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
    let (reached, resume) = fixture
        .fault
        .pause_next_read(
            KeyKind::Custom("exec_history".into()),
            ReadOperation::GetVersioned,
            FaultTiming::After,
        )
        .unwrap();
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
    assert_eq!(fixture.remaining("shutdown").await, 2);
    let mut restarted = fixture.worker(3);
    for _ in 0..4 {
        restarted.tick(BackgroundJob::PendingRepairs).await.unwrap();
    }
    assert_eq!(fixture.remaining("shutdown").await, 0);
}

#[tokio::test]
async fn cleanup_rotates_to_a_small_intent_before_finishing_a_large_one() {
    let fixture = Fixture::new();
    fixture.seed_cleanup("a-large", 30).await;
    fixture.seed_cleanup("z-small", 1).await;
    let mut worker = fixture.worker(3);
    for _ in 0..4 {
        worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
    }
    assert_eq!(fixture.remaining("z-small").await, 0);
    assert_eq!(fixture.remaining("a-large").await, 27);
}

#[tokio::test]
async fn crash_after_page_publication_replays_the_same_history_candidates() {
    let fixture = Fixture::new();
    let key = fixture.seed_cleanup("crash-page", 5).await;
    let mut worker = fixture.worker(3);
    worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
    let _resume = fixture
        .fault
        .pause_next(
            KeyKind::Custom("exec_history".into()),
            WriteOperation::CompareAndDelete,
            FaultTiming::Before,
        )
        .unwrap();
    let mut tick = Box::pin(worker.tick(BackgroundJob::PendingRepairs));
    assert!(poll!(&mut tick).is_pending());
    drop(tick);
    drop(worker);
    let intent: serde_json::Value =
        serde_json::from_str(&fixture.state.get(&key).await.unwrap().unwrap()).unwrap();
    assert_eq!(intent["pending"].as_array().unwrap().len(), 3);
    assert_eq!(fixture.remaining("crash-page").await, 5);
    let mut restarted = fixture.worker(3);
    for _ in 0..8 {
        restarted.tick(BackgroundJob::PendingRepairs).await.unwrap();
    }
    assert_eq!(fixture.remaining("crash-page").await, 0);
}

#[tokio::test]
async fn conditional_delete_conflict_remains_pending_for_fresh_admission() {
    let fixture = Fixture::new();
    let key = fixture.seed_cleanup("conflict", 1).await;
    let event = StateKey::new(
        "ns",
        "tenant",
        KeyKind::Custom("exec_history".into()),
        "conflict:00000001",
    );
    let mut worker = fixture.worker(3);
    worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
    let resume = fixture
        .fault
        .pause_next(
            KeyKind::Custom("exec_history".into()),
            WriteOperation::CompareAndDelete,
            FaultTiming::Before,
        )
        .unwrap();
    let mut tick = Box::pin(worker.tick(BackgroundJob::PendingRepairs));
    assert!(poll!(&mut tick).is_pending());
    fixture
        .state
        .set(&event, "concurrent-update", None)
        .await
        .unwrap();
    resume.send(()).unwrap();
    tick.await.unwrap();
    assert_eq!(
        fixture.state.get(&event).await.unwrap().as_deref(),
        Some("concurrent-update")
    );
    let intent: serde_json::Value =
        serde_json::from_str(&fixture.state.get(&key).await.unwrap().unwrap()).unwrap();
    assert_eq!(intent["completed"], false);
    assert_eq!(intent["pending"].as_array().unwrap().len(), 1);
    for _ in 0..4 {
        worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
    }
    assert_eq!(fixture.remaining("conflict").await, 0);
}

#[tokio::test]
async fn completion_cannot_hide_a_concurrent_intent_extension() {
    let fixture = Fixture::new();
    let key = fixture.seed_cleanup("extended", 1).await;
    let first = StateKey::new(
        "ns",
        "tenant",
        KeyKind::Custom("exec_history".into()),
        "extended:00000001",
    );
    let mut intent: serde_json::Value =
        serde_json::from_str(&fixture.state.get(&key).await.unwrap().unwrap()).unwrap();
    intent["pending"] = json!([first.canonical()]);
    intent["scan_finished"] = json!(true);
    fixture
        .state
        .set(&key, &intent.to_string(), None)
        .await
        .unwrap();
    let mut worker = fixture.worker(3);
    worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
    let resume = fixture
        .fault
        .pause_next(
            KeyKind::Custom("exec_history_retention".into()),
            WriteOperation::CompareAndSwap,
            FaultTiming::After,
        )
        .unwrap();
    let mut tick = Box::pin(worker.tick(BackgroundJob::PendingRepairs));
    assert!(poll!(&mut tick).is_pending());
    let mut extended: serde_json::Value =
        serde_json::from_str(&fixture.state.get(&key).await.unwrap().unwrap()).unwrap();
    assert_eq!(extended["completed"], true);
    extended["completed"] = json!(false);
    extended["scan_finished"] = json!(false);
    extended["cursor"] = serde_json::Value::Null;
    extended["pending"] = json!([]);
    extended["high_water"] = json!(2);
    fixture
        .state
        .set(&key, &extended.to_string(), None)
        .await
        .unwrap();
    fixture
        .state
        .set(
            &StateKey::new(
                "ns",
                "tenant",
                KeyKind::Custom("exec_history".into()),
                "extended:00000002",
            ),
            "later",
            None,
        )
        .await
        .unwrap();
    resume.send(()).unwrap();
    tick.await.unwrap();
    assert!(
        fixture
            .state
            .get_expired_timeouts(fixture.clock.now().timestamp_millis())
            .await
            .unwrap()
            .contains(&key.canonical())
    );
    for _ in 0..4 {
        worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
    }
    assert_eq!(fixture.remaining("extended").await, 0);
}

#[tokio::test]
async fn completed_intent_audit_recovers_a_late_append_without_expiring_newer_history() {
    let fixture = Fixture::new();
    let key = fixture.seed_cleanup("late", 1).await;
    let mut worker = fixture.worker(3);
    for _ in 0..4 {
        worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
    }
    assert_eq!(fixture.remaining("late").await, 0);
    let completed: serde_json::Value =
        serde_json::from_str(&fixture.state.get(&key).await.unwrap().unwrap()).unwrap();
    assert_eq!(completed["completed"], true);
    // An old in-flight writer resumes after the cleanup completion record.
    fixture
        .state
        .set(
            &StateKey::new(
                "ns",
                "tenant",
                KeyKind::Custom("exec_history".into()),
                "late:00000001",
            ),
            "late-old-write",
            None,
        )
        .await
        .unwrap();
    let newer = StateKey::new(
        "ns",
        "tenant",
        KeyKind::Custom("exec_history".into()),
        "late:00000099",
    );
    fixture.state.set(&newer, "newer", None).await.unwrap();
    for _ in 0..4 {
        worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
    }
    assert_eq!(
        fixture.remaining("late").await,
        2,
        "completed metadata is not fast-path pending work"
    );
    // Slow discovery and its separately bounded event-page audit.
    worker.tick(BackgroundJob::Cleanup).await.unwrap();
    worker.tick(BackgroundJob::Cleanup).await.unwrap();
    for _ in 0..4 {
        worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
    }
    assert_eq!(fixture.remaining("late").await, 1);
    assert_eq!(
        fixture.state.get(&newer).await.unwrap().as_deref(),
        Some("newer")
    );
    for _ in 0..4 {
        worker.tick(BackgroundJob::Cleanup).await.unwrap();
    }
    assert_eq!(
        fixture
            .state
            .get_expired_timeouts(fixture.clock.now().timestamp_millis())
            .await
            .unwrap()
            .len(),
        0,
        "newer retained history must not repeatedly enqueue old cleanup work"
    );
}

#[tokio::test]
async fn stale_cleanup_intent_cannot_delete_an_active_owners_history() {
    let fixture = Fixture::new();
    let id = fixture.start().await;
    let key = fixture.seed_cleanup(&id, 3).await;
    let mut worker = fixture.worker(3);
    for _ in 0..4 {
        worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
    }
    assert_eq!(fixture.remaining(&id).await, 3);
    let intent: serde_json::Value =
        serde_json::from_str(&fixture.state.get(&key).await.unwrap().unwrap()).unwrap();
    assert_eq!(intent["completed"], true);
    for _ in 0..4 {
        worker.tick(BackgroundJob::Cleanup).await.unwrap();
    }
    assert_eq!(fixture.remaining(&id).await, 3);
}

#[tokio::test]
async fn malformed_owner_scope_retains_data_without_blocking_an_independent_intent() {
    let fixture = Fixture::new();
    let key = fixture.seed_cleanup("a-bad", 1).await;
    fixture.seed_cleanup("z-good", 1).await;
    let mut bad: serde_json::Value =
        serde_json::from_str(&fixture.state.get(&key).await.unwrap().unwrap()).unwrap();
    bad["owner"] = serde_json::to_value(StateKey::new(
        "ns",
        "different-tenant",
        KeyKind::Chain,
        "a-bad",
    ))
    .unwrap();
    fixture
        .state
        .set(&key, &bad.to_string(), None)
        .await
        .unwrap();
    let mut worker = fixture.worker(3);
    let mut failures = 0;
    for _ in 0..4 {
        failures += usize::from(worker.tick(BackgroundJob::PendingRepairs).await.is_err());
    }
    assert_eq!(failures, 1);
    assert_eq!(fixture.remaining("a-bad").await, 1);
    assert_eq!(fixture.remaining("z-good").await, 0);
}
