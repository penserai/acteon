use std::sync::Arc;
use std::time::Duration;

use acteon_core::{
    Action, ChainStatus,
    chain::{ChainConfig, ChainStepConfig, SignalStepConfig, TimerStepConfig},
};
use acteon_gateway::{BackgroundJob, BackgroundProcessorBuilder, Gateway, GatewayBuilder};
use acteon_rules::ir::{
    expr::{BinaryOp, Expr},
    rule::{Rule, RuleAction},
};
use acteon_state::{
    KeyKind, StateKey, StateStore,
    testing::faults::{FaultStore, FaultTiming, WriteOperation},
};
use acteon_state_memory::{MemoryDistributedLock, MemoryStateStore};
use acteon_time::{Clock, ManualClock};
use futures::poll;
use serde_json::json;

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

    fn gateway(&self, step: ChainStepConfig) -> Gateway {
        GatewayBuilder::new()
            .clock(self.clock.clone())
            .state(self.fault.clone())
            .lock(Arc::new(MemoryDistributedLock::with_clock(
                self.clock.clone(),
            )))
            .chain(ChainConfig::new("flow").with_step(step))
            .rules(vec![
                Rule::new(
                    "start",
                    Expr::Binary(
                        BinaryOp::Eq,
                        Box::new(Expr::Field(
                            Box::new(Expr::Ident("action".into())),
                            "action_type".into(),
                        )),
                        Box::new(Expr::String("start".into())),
                    ),
                    RuleAction::Chain {
                        chain: "flow".into(),
                    },
                ),
                Rule::new(
                    "accept-cancellation-notice",
                    Expr::Binary(
                        BinaryOp::Eq,
                        Box::new(Expr::Field(
                            Box::new(Expr::Ident("action".into())),
                            "action_type".into(),
                        )),
                        Box::new(Expr::String("chain_cancelled".into())),
                    ),
                    RuleAction::Suppress,
                ),
            ])
            .build()
            .unwrap()
    }

    async fn cleanup(&self, gateway: Gateway) {
        let gateway = Arc::new(gateway);
        let group_manager = gateway.as_ref().group_manager();
        let metrics = gateway.as_ref().metrics_arc();
        let (mut worker, _) = BackgroundProcessorBuilder::new()
            .clock(self.clock.clone())
            .state(self.fault.clone())
            .group_manager(group_manager)
            .metrics(metrics)
            .gateway(gateway.clone())
            .build()
            .unwrap();
        worker.tick(BackgroundJob::Cleanup).await.unwrap();
    }

    async fn start(&self, gateway: &Gateway) -> String {
        let outcome = gateway
            .dispatch(
                Action::new("ns", "tenant", "timer", "start", json!({})),
                None,
            )
            .await
            .unwrap();
        let acteon_core::ActionOutcome::ChainStarted { chain_id, .. } = outcome else {
            panic!("chain did not start")
        };
        chain_id
    }
}

fn timer() -> ChainStepConfig {
    ChainStepConfig::new_timer(
        "nap",
        TimerStepConfig {
            duration_seconds: Some(5),
            until: None,
        },
    )
}

fn signal() -> ChainStepConfig {
    ChainStepConfig::new_wait_for_signal(
        "wait",
        SignalStepConfig {
            signal_name: "continue".into(),
            timeout_seconds: None,
            on_timeout: None,
        },
    )
}

fn pending(id: &str) -> StateKey {
    StateKey::new("ns", "tenant", KeyKind::PendingChains, id)
}

fn ticket_worker(
    f: &Fixture,
    gateway: Arc<Gateway>,
    records: usize,
) -> acteon_gateway::BackgroundProcessor {
    BackgroundProcessorBuilder::new()
        .clock(f.clock.clone())
        .state(f.fault.clone())
        .group_manager(gateway.group_manager())
        .metrics(gateway.metrics_arc())
        .gateway(gateway)
        .config(acteon_gateway::BackgroundConfig {
            recovery_budget: acteon_state::scan::ScanBudget {
                max_records: records,
                max_pages: 1,
                page_size: records,
                max_duration: Duration::from_secs(10),
            },
            ..Default::default()
        })
        .build()
        .unwrap()
        .0
}

#[tokio::test]
async fn parent_cancellation_recovery_admits_one_descendant_per_record_budget() {
    assert_bounded_cancellation_recovery(false).await;
}

#[tokio::test]
async fn reverse_ordered_descendants_recover_across_a_worker_restart() {
    assert_bounded_cancellation_recovery(true).await;
}

async fn assert_bounded_cancellation_recovery(reverse: bool) {
    let f = Fixture::new();
    let gateway = Arc::new(f.gateway(timer()));
    let mut ids = Vec::new();
    for _ in 0..10 {
        ids.push(f.start(&gateway).await);
    }
    ids.sort();
    let root = ids.last().unwrap();
    let mut descendants = ids[..ids.len() - 1].to_vec();
    if reverse {
        descendants.reverse();
    }
    // Model an interrupted root cancellation and a deep chain of children.
    // The durable reverse relation survives even if every parent's cached
    // child list was lost. Put the root last to visit its first child first.
    for id in &ids {
        let mut chain = gateway
            .get_chain_status("ns", "tenant", id)
            .await
            .unwrap()
            .unwrap();
        if id == root {
            chain.status = ChainStatus::Cancelled;
        } else {
            let index = descendants.iter().position(|child| child == id).unwrap();
            chain.parent_chain_id = Some(if index == 0 {
                root.clone()
            } else {
                descendants[index - 1].clone()
            });
        }
        assert!(chain.child_chain_ids.is_empty());
        f.state
            .set(
                &StateKey::new("ns", "tenant", KeyKind::Chain, id.as_str()),
                &serde_json::to_string(&chain).unwrap(),
                None,
            )
            .await
            .unwrap();
    }
    let mut worker = ticket_worker(&f, gateway.clone(), 1);
    let mut previous = 1;
    for turn in 0..200 {
        if reverse && turn == 13 {
            // Process-local cursors disappear, while canonical child relations
            // and completed cancellations must still lead to all descendants.
            worker = ticket_worker(&f, gateway.clone(), 1);
        }
        worker.tick(BackgroundJob::Cleanup).await.unwrap();
        let mut cancelled = 0;
        for id in &ids {
            cancelled += usize::from(
                gateway
                    .get_chain_status("ns", "tenant", id)
                    .await
                    .unwrap()
                    .unwrap()
                    .status
                    == ChainStatus::Cancelled,
            );
        }
        assert!(cancelled >= previous);
        assert!(
            cancelled <= previous + 1,
            "one admitted row must not recurse"
        );
        if !reverse {
            assert_eq!(cancelled, previous + 1);
        }
        if cancelled == ids.len() {
            return;
        }
        previous = cancelled;
    }
    panic!("bounded canonical sweeps must eventually cancel every descendant");
}

#[tokio::test]
async fn pending_repair_turns_do_not_let_a_large_tenant_starve_a_small_one() {
    use acteon_state::repair::RepairQueue;
    let f = Fixture::new();
    let gateway = Arc::new(f.gateway(timer()));
    let mut small = None;
    for tenant in std::iter::repeat_n("a-large", 9).chain(std::iter::once("z-small")) {
        let outcome = gateway
            .dispatch(Action::new("ns", tenant, "timer", "start", json!({})), None)
            .await
            .unwrap();
        let acteon_core::ActionOutcome::ChainStarted { chain_id, .. } = outcome else {
            panic!("chain start");
        };
        let key = StateKey::new("ns", tenant, KeyKind::PendingChains, chain_id);
        f.state.delete(&key).await.unwrap();
        if tenant == "z-small" {
            small = Some(key);
        }
    }
    let small = small.unwrap();
    let mut worker = ticket_worker(&f, gateway, 1);
    worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
    assert!(f.state.get(&small).await.unwrap().is_none());
    worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
    assert!(
        f.state.get(&small).await.unwrap().is_some(),
        "second tenant gets the next turn"
    );
    let queue = RepairQueue::new("chains").unwrap();
    for _ in 0..30 {
        worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
        if queue
            .scopes_page(&*f.state, None, 8)
            .await
            .unwrap()
            .entries
            .is_empty()
        {
            break;
        }
    }
    assert_eq!(
        f.state
            .scan_keys_by_kind(KeyKind::PendingChains)
            .await
            .unwrap()
            .len(),
        10
    );
    assert!(
        queue
            .scopes_page(&*f.state, None, 8)
            .await
            .unwrap()
            .entries
            .is_empty(),
        "idle tenant scopes stop consuming scheduling turns"
    );
}

#[tokio::test]
async fn canonical_repair_recovers_a_missing_ticket_without_rolling_back_the_chain() {
    let f = Fixture::new();
    let gateway = Arc::new(f.gateway(timer()));
    f.fault
        .fail_next(
            KeyKind::Custom("repair_chains".into()),
            WriteOperation::CheckAndSet,
            FaultTiming::Before,
        )
        .unwrap();
    let id = f.start(&gateway).await;
    f.state.delete(&pending(&id)).await.unwrap();
    let mut worker = ticket_worker(&f, gateway, 8);
    worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
    assert!(f.state.get(&pending(&id)).await.unwrap().is_none());
    worker.tick(BackgroundJob::Cleanup).await.unwrap();
    assert!(f.state.get(&pending(&id)).await.unwrap().is_some());
    assert_eq!(f.fault.consumed(), 1);
}

#[tokio::test]
async fn ticket_audit_recovers_catalog_write_failure_even_if_canonical_repair_fails() {
    use acteon_state::repair::RepairQueue;
    let f = Fixture::new();
    let gateway = Arc::new(f.gateway(timer()));
    f.fault
        .fail_next(
            KeyKind::Custom("repair_scopes_chains".into()),
            WriteOperation::Set,
            FaultTiming::Before,
        )
        .unwrap();
    let id = f.start(&gateway).await;
    f.state.delete(&pending(&id)).await.unwrap();
    let mut worker = ticket_worker(&f, gateway, 8);
    worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
    assert!(f.state.get(&pending(&id)).await.unwrap().is_none());
    f.fault
        .fail_next(
            KeyKind::PendingChains,
            WriteOperation::Set,
            FaultTiming::Before,
        )
        .unwrap();
    assert!(worker.tick(BackgroundJob::Cleanup).await.is_err());
    assert!(f.state.get(&pending(&id)).await.unwrap().is_none());
    let queue = RepairQueue::new("chains").unwrap();
    assert_eq!(
        queue
            .scopes_page(&*f.state, None, 8)
            .await
            .unwrap()
            .entries
            .len(),
        1
    );
    worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
    assert!(f.state.get(&pending(&id)).await.unwrap().is_some());
    assert!(
        queue
            .scopes_page(&*f.state, None, 8)
            .await
            .unwrap()
            .entries
            .is_empty()
    );
}

#[tokio::test]
async fn cleanup_bounds_chain_discovery_and_continues_after_a_record_failure() {
    use acteon_gateway::BackgroundConfig;
    use acteon_state::scan::ScanBudget;
    let f = Fixture::new();
    let gateway = Arc::new(f.gateway(timer()));
    for _ in 0..10 {
        let id = f.start(&gateway).await;
        f.state.delete(&pending(&id)).await.unwrap();
        f.state
            .remove_chain_ready_index(&pending(&id))
            .await
            .unwrap();
    }
    let (mut worker, _) = BackgroundProcessorBuilder::new()
        .clock(f.clock.clone())
        .state(f.fault.clone())
        .group_manager(gateway.group_manager())
        .metrics(gateway.metrics_arc())
        .gateway(gateway.clone())
        .config(BackgroundConfig {
            recovery_budget: ScanBudget {
                max_records: 3,
                max_pages: 1,
                page_size: 3,
                max_duration: Duration::from_secs(10),
            },
            ..Default::default()
        })
        .build()
        .unwrap();
    f.fault
        .fail_next(
            KeyKind::PendingChains,
            WriteOperation::Set,
            FaultTiming::Before,
        )
        .unwrap();
    assert!(worker.tick(BackgroundJob::Cleanup).await.is_err());
    assert_eq!(
        f.state
            .scan_keys_by_kind(KeyKind::PendingChains)
            .await
            .unwrap()
            .len(),
        2
    );
    // The failed row does not stop later rows. It remains canonical and is
    // repaired on the next traversal; the opaque page cursor is not reset.
    for expected in [5, 8, 9, 10] {
        worker.tick(BackgroundJob::Cleanup).await.unwrap();
        assert_eq!(
            f.state
                .scan_keys_by_kind(KeyKind::PendingChains)
                .await
                .unwrap()
                .len(),
            expected
        );
    }
}

#[tokio::test]
async fn shutdown_finishes_one_admitted_chain_repair_without_admitting_the_next() {
    use acteon_gateway::BackgroundConfig;
    use acteon_state::testing::faults::ReadOperation;
    let f = Fixture::new();
    let gateway = Arc::new(f.gateway(timer()));
    for _ in 0..2 {
        let id = f.start(&gateway).await;
        f.state.delete(&pending(&id)).await.unwrap();
    }
    let (reached, resume) = f
        .fault
        .pause_next_read(
            KeyKind::Chain,
            ReadOperation::GetVersioned,
            FaultTiming::After,
        )
        .unwrap();
    let (mut worker, shutdown) = BackgroundProcessorBuilder::new()
        .clock(f.clock.clone())
        .state(f.fault.clone())
        .group_manager(gateway.group_manager())
        .metrics(gateway.metrics_arc())
        .gateway(gateway.clone())
        .config(BackgroundConfig {
            enable_group_flush: false,
            enable_timeout_processing: false,
            enable_chain_advancement: false,
            enable_silence_sync: false,
            enable_time_interval_sync: false,
            enable_group_sync: false,
            ..Default::default()
        })
        .build()
        .unwrap();
    let task = tokio::spawn(async move {
        worker.run().await;
    });
    tokio::time::timeout(Duration::from_secs(5), reached)
        .await
        .unwrap()
        .unwrap();
    shutdown.send(()).await.unwrap();
    assert!(!task.is_finished(), "the admitted repair is still paused");
    resume.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        f.state
            .scan_keys_by_kind(KeyKind::PendingChains)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn failed_task_projection_does_not_suppress_terminal_history_for_the_same_chain() {
    let f = Fixture::new();
    let gateway = Arc::new(f.gateway(timer()));
    let id = f.start(&gateway).await;
    let mut chain = gateway
        .get_chain_status("ns", "tenant", &id)
        .await
        .unwrap()
        .unwrap();
    // Simulate a committed terminal chain before its independent projections.
    chain.status = ChainStatus::Completed;
    chain.terminal_outcome = Some("chain_completed".into());
    chain.task_id = Some("broken-task".into());
    f.state
        .set(
            &StateKey::new("ns", "tenant", KeyKind::Chain, &id),
            &serde_json::to_string(&chain).unwrap(),
            None,
        )
        .await
        .unwrap();
    f.state
        .set(
            &StateKey::new("ns", "tenant", KeyKind::A2aTask, "broken-task"),
            "corrupt",
            None,
        )
        .await
        .unwrap();
    let (mut worker, _) = BackgroundProcessorBuilder::new()
        .clock(f.clock.clone())
        .state(f.fault.clone())
        .group_manager(gateway.group_manager())
        .metrics(gateway.metrics_arc())
        .gateway(gateway.clone())
        .build()
        .unwrap();
    for _ in 0..2 {
        assert!(worker.tick(BackgroundJob::Cleanup).await.is_err());
        let history = gateway
            .get_execution_history("ns", "tenant", &id)
            .await
            .unwrap();
        assert_eq!(
            history
                .events
                .iter()
                .filter(|entry| matches!(
                    entry.event,
                    acteon_core::ExecutionEventType::ExecutionCompleted
                ))
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn cleanup_repairs_interrupted_chain_start_discovery() {
    let f = Fixture::new();
    let gateway = f.gateway(timer());
    f.fault
        .fail_next(
            KeyKind::PendingChains,
            WriteOperation::Set,
            FaultTiming::Before,
        )
        .unwrap();
    assert!(
        gateway
            .dispatch(
                Action::new("ns", "tenant", "timer", "start", json!({})),
                None
            )
            .await
            .is_err()
    );
    assert_eq!(f.fault.consumed(), 1);
    let rows = f.state.scan_keys_by_kind(KeyKind::Chain).await.unwrap();
    assert_eq!(rows.len(), 1);
    let id = rows[0].0.rsplit(':').next().unwrap().to_owned();
    assert!(f.state.get(&pending(&id)).await.unwrap().is_none());

    drop(gateway);
    f.cleanup(f.gateway(timer())).await;

    assert!(f.state.get(&pending(&id)).await.unwrap().is_some());
    assert!(
        f.state
            .get_ready_chains(f.clock.now().timestamp_millis())
            .await
            .unwrap()
            .iter()
            .any(|key| key.ends_with(&id))
    );
}

#[tokio::test]
async fn cleanup_rebuilds_a_lost_buffered_signal_wake() {
    let f = Fixture::new();
    let gateway = f.gateway(signal());
    let id = f.start(&gateway).await;
    gateway.advance_chain("ns", "tenant", &id).await.unwrap();
    assert_eq!(
        gateway
            .get_chain_status("ns", "tenant", &id)
            .await
            .unwrap()
            .unwrap()
            .status,
        ChainStatus::WaitingSignal
    );
    gateway
        .signal_chain("ns", "tenant", &id, "continue", json!({"go":true}))
        .await
        .unwrap();
    f.state.delete(&pending(&id)).await.unwrap();
    f.state
        .remove_chain_ready_index(&pending(&id))
        .await
        .unwrap();

    drop(gateway);
    f.cleanup(f.gateway(signal())).await;
    assert!(f.state.get(&pending(&id)).await.unwrap().is_some());
    assert!(
        f.state
            .get_ready_chains(f.clock.now().timestamp_millis())
            .await
            .unwrap()
            .iter()
            .any(|key| key.ends_with(&id))
    );
}

#[tokio::test]
async fn delayed_terminal_cleanup_preserves_reset_discovery() {
    let f = Fixture::new();
    let gateway = f.gateway(timer());
    let id = f.start(&gateway).await;
    gateway.advance_chain("ns", "tenant", &id).await.unwrap();

    let resume = f
        .fault
        .pause_next(
            KeyKind::PendingChains,
            WriteOperation::Delete,
            FaultTiming::Before,
        )
        .unwrap();
    let mut cancel = Box::pin(gateway.cancel_chain("ns", "tenant", &id, None, None));
    assert!(poll!(&mut cancel).is_pending());
    f.clock.advance_to(Duration::from_secs(31)).unwrap();
    gateway
        .reset_execution("ns", "tenant", &id, "nap", None)
        .await
        .unwrap();
    resume.send(()).unwrap();
    cancel.await.unwrap();

    assert_eq!(
        gateway
            .get_chain_status("ns", "tenant", &id)
            .await
            .unwrap()
            .unwrap()
            .status,
        ChainStatus::Running
    );
    assert!(f.state.get(&pending(&id)).await.unwrap().is_some());
    assert!(
        f.state
            .get_ready_chains(f.clock.now().timestamp_millis())
            .await
            .unwrap()
            .iter()
            .any(|key| key.ends_with(&id))
    );
}
