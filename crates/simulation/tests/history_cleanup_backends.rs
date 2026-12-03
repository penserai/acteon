//! Cross-client qualification of durable history pages on real state backends.

use std::{collections::HashMap, sync::Arc, time::Duration};

use acteon_gateway::{
    BackgroundConfig, BackgroundJob, BackgroundProcessor, BackgroundProcessorBuilder,
    GatewayBuilder, GatewayMetrics, GroupManager,
};
use acteon_state::{
    KeyKind, StateKey, StateStore,
    scan::ScanBudget,
    testing::faults::{FaultStore, FaultTiming, WriteOperation},
};
use acteon_state_memory::{MemoryDistributedLock, MemoryStateStore};
use acteon_time::{Clock, ManualClock};
use serde_json::json;

fn worker(state: Arc<dyn StateStore>, clock: Arc<ManualClock>) -> BackgroundProcessor {
    let gateway = Arc::new(
        GatewayBuilder::new()
            .state(state.clone())
            .clock(clock.clone())
            .lock(Arc::new(MemoryDistributedLock::with_clock(clock.clone())))
            .build()
            .unwrap(),
    );
    BackgroundProcessorBuilder::new()
        .state(state)
        .clock(clock.clone())
        .gateway(gateway)
        .group_manager(Arc::new(GroupManager::with_clock(clock)))
        .metrics(Arc::new(GatewayMetrics::default()))
        .config(BackgroundConfig {
            enable_retention_reaper: true,
            recovery_budget: ScanBudget {
                max_records: 3,
                max_pages: 1,
                page_size: 3,
                max_duration: Duration::from_secs(5),
            },
            ..Default::default()
        })
        .build()
        .unwrap()
        .0
}

fn history(sequence: u64) -> StateKey {
    StateKey::new(
        "history-contract",
        "tenant",
        KeyKind::Custom("exec_history".into()),
        format!("gone:{sequence:08}"),
    )
}

async fn remaining(state: &dyn StateStore) -> usize {
    let mut count = 0;
    for sequence in 1..=7 {
        count += usize::from(state.get(&history(sequence)).await.unwrap().is_some());
    }
    count
}

async fn bootstrap_indexes(writer: &dyn StateStore) {
    // Explicit setup completes any backend index bootstrap. Its own bounded
    // migration contract is tested in the backend suites; this test exercises
    // cross-client checkpoint reuse, missing hints, and late-write recovery.
    for kind in ["exec_history", "exec_history_retention"] {
        let mut cursor = None;
        loop {
            let page = writer
                .scan_keys_page_bounded(
                    "history-contract",
                    "tenant",
                    KeyKind::Custom(kind.into()),
                    None,
                    cursor.as_deref(),
                    64,
                )
                .await
                .unwrap();
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
    }
    // The slow audit uses a separate cross-scope index. Redis bootstraps it
    // independently of the scoped index above, scanning the shared database in
    // bounded steps even when this test's prefix contains only a few records.
    bootstrap_kind(writer, KeyKind::Custom("exec_history_retention".into())).await;
}

async fn bootstrap_kind(state: &dyn StateStore, kind: KeyKind) {
    let mut cursor = None;
    loop {
        let page = state
            .scan_keys_by_kind_page_bounded(kind.clone(), cursor.as_deref(), 64)
            .await
            .unwrap();
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
}

async fn contract(writer: Arc<dyn StateStore>, reader: Arc<dyn StateStore>) {
    let clock = Arc::new(ManualClock::new(
        chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
    ));
    let key = StateKey::new(
        "history-contract",
        "tenant",
        KeyKind::Custom("exec_history_retention".into()),
        "intent",
    );
    for sequence in 1..=7 {
        writer.set(&history(sequence), "old", None).await.unwrap();
    }
    writer.set(&history(99), "newer", None).await.unwrap();
    writer
        .set(
            &key,
            &json!({"owner": StateKey::new("history-contract", "tenant", KeyKind::Chain, "gone"),
        "intent_id":"intent", "high_water":7, "expires_at":clock.now()})
            .to_string(),
            None,
        )
        .await
        .unwrap();
    writer
        .index_timeout(&key, clock.now().timestamp_millis())
        .await
        .unwrap();
    bootstrap_indexes(writer.as_ref()).await;
    let mut first = worker(writer.clone(), clock.clone());
    for _ in 0..64 {
        let before = remaining(reader.as_ref()).await;
        first.tick(BackgroundJob::PendingRepairs).await.unwrap();
        let after = remaining(reader.as_ref()).await;
        assert!(before - after <= 3);
        if after < 7 {
            break;
        }
    }
    assert_eq!(remaining(reader.as_ref()).await, 4);
    drop(first);
    let mut restarted = worker(reader.clone(), clock.clone());
    for _ in 0..64 {
        let before = remaining(writer.as_ref()).await;
        restarted.tick(BackgroundJob::PendingRepairs).await.unwrap();
        let after = remaining(writer.as_ref()).await;
        assert!(before - after <= 3);
        if after == 0 {
            break;
        }
    }
    assert_eq!(remaining(writer.as_ref()).await, 0);
    assert_eq!(
        writer.get(&history(99)).await.unwrap().as_deref(),
        Some("newer")
    );
    // Clear the hint and resume an old append after completion. Only the slow
    // intent/history audit can make this row pending again.
    writer.remove_timeout_index(&key).await.unwrap();
    writer.set(&history(1), "late", None).await.unwrap();
    for _ in 0..128 {
        restarted.tick(BackgroundJob::Cleanup).await.unwrap();
        restarted.tick(BackgroundJob::PendingRepairs).await.unwrap();
        if writer.get(&history(1)).await.unwrap().is_none() {
            break;
        }
    }
    assert!(writer.get(&history(1)).await.unwrap().is_none());
    assert_eq!(
        writer.get(&history(99)).await.unwrap().as_deref(),
        Some("newer")
    );
    writer.delete(&history(99)).await.unwrap();
    writer.delete(&key).await.unwrap();
    writer.remove_timeout_index(&key).await.unwrap();
    Box::pin(query_projection_contract(writer.clone(), reader.clone())).await;
    Box::pin(legacy_sequence_quarantine(writer.clone(), reader.clone())).await;
    Box::pin(workflow_handoff(writer.clone(), reader.clone())).await;
    Box::pin(policy_handoff(writer, reader)).await;
}

async fn query_projection_contract(writer: Arc<dyn StateStore>, reader: Arc<dyn StateStore>) {
    let kind = KeyKind::Custom("execution_listing".into());
    let mut keys = Vec::new();
    for (rank, id) in [(1, "newest"), (2, "middle"), (3, "oldest")] {
        let key = StateKey::new(
            "history-contract",
            "tenant",
            kind.clone(),
            format!("{rank:020}:{id}"),
        );
        writer.set(&key, id, None).await.unwrap();
        keys.push(key);
    }
    let mut cursor = None;
    let mut ids = Vec::new();
    loop {
        let page = reader
            .scan_keys_page_bounded(
                "history-contract",
                "tenant",
                kind.clone(),
                None,
                cursor.as_deref(),
                2,
            )
            .await
            .unwrap();
        assert!(page.entries.len() <= 2);
        // Ordered native indexes may inspect one lookahead candidate to prove
        // the continuation; admission remains capped at two returned rows.
        assert!(page.examined <= 3);
        ids.extend(page.entries.into_iter().map(|(_, value)| value));
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(ids, ["newest", "middle", "oldest"]);
    for key in keys {
        writer.delete(&key).await.unwrap();
    }
}

async fn legacy_sequence_quarantine(writer: Arc<dyn StateStore>, reader: Arc<dyn StateStore>) {
    let history = StateKey::new(
        "history-contract",
        "tenant",
        KeyKind::Custom("exec_history".into()),
        "legacy-orphan:00000007",
    );
    let counter = StateKey::new(
        "history-contract",
        "tenant",
        KeyKind::Custom("exec_history_seq".into()),
        "legacy-orphan",
    );
    writer.set(&history, "legacy", None).await.unwrap();
    writer.delete(&counter).await.unwrap();
    let gateway = GatewayBuilder::new()
        .state(reader.clone())
        .lock(Arc::new(MemoryDistributedLock::new()))
        .build()
        .unwrap();
    gateway
        .append_execution_history(
            "history-contract",
            "tenant",
            "legacy-orphan",
            acteon_core::ExecutionEventType::ExecutionCompleted,
            None,
        )
        .await;
    assert_eq!(
        writer.get(&history).await.unwrap().as_deref(),
        Some("legacy")
    );
    let quarantine = i64::MAX.to_string();
    assert_eq!(
        writer.get(&counter).await.unwrap().as_deref(),
        Some(quarantine.as_str())
    );
    writer.delete(&history).await.unwrap();
    writer.delete(&counter).await.unwrap();
}

struct PolicyCase {
    policy_key: StateKey,
    owner: StateKey,
    history: StateKey,
    counter: StateKey,
    policy: serde_json::Value,
}

fn policy_case(clock: &ManualClock) -> PolicyCase {
    let policy_key = StateKey::new(
        "_system",
        "_retention",
        KeyKind::Retention,
        "history-policy",
    );
    let owner = StateKey::new("history-contract", "tenant", KeyKind::Chain, "policy-owner");
    let history = StateKey::new(
        "history-contract",
        "tenant",
        KeyKind::Custom("exec_history".into()),
        "policy-owner:00000001",
    );
    let counter = StateKey::new(
        "history-contract",
        "tenant",
        KeyKind::Custom("exec_history_seq".into()),
        "policy-owner",
    );
    let policy = json!({"id":"history-policy","namespace":"history-contract","tenant":"tenant",
        "enabled":true,"state_ttl_seconds":1,"compliance_hold":false,"created_at":clock.now(),"updated_at":clock.now()});
    PolicyCase {
        policy_key,
        owner,
        history,
        counter,
        policy,
    }
}

async fn policy_handoff(writer: Arc<dyn StateStore>, reader: Arc<dyn StateStore>) {
    let clock = Arc::new(ManualClock::new(
        chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
    ));
    let PolicyCase {
        policy_key,
        owner,
        history,
        counter,
        mut policy,
    } = policy_case(&clock);
    writer
        .set(&policy_key, &policy.to_string(), None)
        .await
        .unwrap();
    writer
        .set(
            &owner,
            &json!({"status":"completed","started_at":clock.now() - chrono::Duration::seconds(10)})
                .to_string(),
            None,
        )
        .await
        .unwrap();
    writer
        .set(&history, "orphan candidate", None)
        .await
        .unwrap();
    writer.set(&counter, "1", None).await.unwrap();
    for kind in [KeyKind::Retention, KeyKind::Chain] {
        bootstrap_kind(writer.as_ref(), kind).await;
    }
    let fault = Arc::new(FaultStore::new(writer.clone()));
    let mut processor = worker(fault.clone(), clock.clone());
    race_policy_allocation(&mut processor, &fault, reader.as_ref(), &counter).await;
    assert!(reader.get(&owner).await.unwrap().is_some());
    fault
        .fail_next(
            KeyKind::Chain,
            WriteOperation::DeleteWithReceipt,
            FaultTiming::After,
        )
        .unwrap();
    // Native filtered scans can return empty pages while examining other kinds.
    for _ in 0..64 {
        processor.tick(BackgroundJob::Retention).await.unwrap();
        if fault.consumed() == 2 {
            break;
        }
    }
    assert_eq!(fault.consumed(), 2);
    assert!(reader.get(&owner).await.unwrap().is_none());
    let delayed = StateKey::new(
        "history-contract",
        "tenant",
        KeyKind::Custom("exec_history".into()),
        "policy-owner:00000002",
    );
    reader.set(&delayed, "delayed append", None).await.unwrap();
    assert_policy_owner_gone(reader.clone(), clock.clone()).await;
    let receipt = policy_receipt(reader.as_ref()).await;
    policy["compliance_hold"] = json!(true);
    reader
        .set(&policy_key, &policy.to_string(), None)
        .await
        .unwrap();
    let mut recovered = worker(reader.clone(), clock.clone());
    recover_hint(
        &mut recovered,
        reader.as_ref(),
        &receipt,
        clock.now().timestamp_millis(),
    )
    .await;
    for _ in 0..4 {
        recovered.tick(BackgroundJob::PendingRepairs).await.unwrap();
    }
    assert!(writer.get(&history).await.unwrap().is_some());
    assert!(writer.get(&delayed).await.unwrap().is_some());
    policy["compliance_hold"] = json!(false);
    writer
        .set(&policy_key, &policy.to_string(), None)
        .await
        .unwrap();
    clock.advance_to(Duration::from_secs(6)).unwrap();
    for _ in 0..8 {
        recovered.tick(BackgroundJob::PendingRepairs).await.unwrap();
    }
    assert!(writer.get(&history).await.unwrap().is_none());
    assert!(writer.get(&delayed).await.unwrap().is_none());
    for key in [&policy_key, &counter, &receipt] {
        writer.delete(key).await.unwrap();
    }
    writer.remove_timeout_index(&receipt).await.unwrap();
}

async fn policy_receipt(reader: &dyn StateStore) -> StateKey {
    let committed_rows = reader
        .scan_keys(
            "history-contract",
            "tenant",
            KeyKind::Custom("exec_history_retention".into()),
            None,
        )
        .await
        .unwrap();
    assert_eq!(committed_rows.len(), 1);
    let committed: serde_json::Value = serde_json::from_str(&committed_rows[0].1).unwrap();
    assert_eq!(committed["high_water"], 2);
    StateKey::new(
        "history-contract",
        "tenant",
        KeyKind::Custom("exec_history_retention".into()),
        committed_rows[0].0.splitn(4, ':').nth(3).unwrap(),
    )
}

async fn assert_policy_owner_gone(state: Arc<dyn StateStore>, clock: Arc<ManualClock>) {
    let gateway = GatewayBuilder::new()
        .state(state.clone())
        .clock(clock.clone())
        .lock(Arc::new(MemoryDistributedLock::with_clock(clock)))
        .build()
        .unwrap();
    gateway
        .append_execution_history(
            "history-contract",
            "tenant",
            "policy-owner",
            acteon_core::ExecutionEventType::ExecutionCompleted,
            None,
        )
        .await;
    let forbidden = StateKey::new(
        "history-contract",
        "tenant",
        KeyKind::Custom("exec_history".into()),
        "policy-owner:00000003",
    );
    assert!(state.get(&forbidden).await.unwrap().is_none());
}

async fn race_policy_allocation(
    processor: &mut BackgroundProcessor,
    fault: &FaultStore,
    reader: &dyn StateStore,
    counter: &StateKey,
) {
    let resume = fault
        .pause_next(
            KeyKind::Chain,
            WriteOperation::DeleteWithReceipt,
            FaultTiming::Before,
        )
        .unwrap();
    let deletion = Box::pin(async {
        for _ in 0..64 {
            processor.tick(BackgroundJob::Retention).await.unwrap();
            if fault.consumed() == 1 {
                break;
            }
        }
    });
    let allocation = async {
        while fault.consumed() == 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        reader.increment(counter, 1, None).await.unwrap();
        resume.send(()).unwrap();
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(deletion, allocation);
    })
    .await
    .unwrap();
    assert_eq!(fault.consumed(), 1);
}

async fn recover_hint(
    worker: &mut BackgroundProcessor,
    state: &dyn StateStore,
    receipt: &StateKey,
    now: i64,
) {
    for _ in 0..64 {
        worker.tick(BackgroundJob::Cleanup).await.unwrap();
        worker.tick(BackgroundJob::PendingRepairs).await.unwrap();
        if state
            .get_expired_timeouts(now + 10_000)
            .await
            .unwrap()
            .contains(&receipt.canonical())
        {
            return;
        }
    }
    panic!("bounded audit did not restore the committed policy receipt hint");
}

async fn load_workflow(state: &dyn StateStore, key: &StateKey) -> acteon_core::WorkflowExecution {
    serde_json::from_str(&state.get(key).await.unwrap().unwrap()).unwrap()
}

async fn workflow_handoff(writer: Arc<dyn StateStore>, reader: Arc<dyn StateStore>) {
    let clock = Arc::new(ManualClock::new(
        chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
    ));
    let fault = Arc::new(FaultStore::new(writer.clone()));
    let gateway = GatewayBuilder::new()
        .state(fault.clone())
        .clock(clock.clone())
        .lock(Arc::new(MemoryDistributedLock::with_clock(clock.clone())))
        .build()
        .unwrap();
    let execution = gateway
        .start_workflow(
            "history-contract",
            "tenant",
            "flow",
            "q",
            json!({}),
            HashMap::new(),
        )
        .await
        .unwrap();
    fault
        .fail_next(
            KeyKind::Custom("exec_history_retention".into()),
            WriteOperation::CheckAndSet,
            FaultTiming::After,
        )
        .unwrap();
    gateway
        .cancel_workflow("history-contract", "tenant", &execution.execution_id, None)
        .await
        .unwrap();
    assert_eq!(fault.consumed(), 1);
    let key = StateKey::new(
        "history-contract",
        "tenant",
        KeyKind::Custom("workflow_exec".into()),
        &execution.execution_id,
    );
    let prepared = load_workflow(reader.as_ref(), &key).await;
    let marker = prepared.history_retention.unwrap();
    assert!(!marker.applied);
    assert!(!prepared.close_pending);
    drop(gateway);
    let recovered = GatewayBuilder::new()
        .state(reader.clone())
        .clock(clock.clone())
        .lock(Arc::new(MemoryDistributedLock::with_clock(clock.clone())))
        .build()
        .unwrap();
    recovered.reconcile_workflow_discovery().await.unwrap();
    let applied = load_workflow(writer.as_ref(), &key).await;
    let applied = applied.history_retention.unwrap();
    assert!(applied.applied);
    assert_eq!(applied.intent_id, marker.intent_id);
    assert_eq!(applied.expires_at, marker.expires_at);
    recovered
        .append_execution_history(
            "history-contract",
            "tenant",
            &execution.execution_id,
            acteon_core::ExecutionEventType::SearchAttributesUpserted {
                attributes: HashMap::new(),
            },
            None,
        )
        .await;
    expire_workflow_history(
        writer.clone(),
        reader,
        &recovered,
        clock,
        &execution.execution_id,
    )
    .await;
    writer.delete(&key).await.unwrap();
    let intent = StateKey::new(
        "history-contract",
        "tenant",
        KeyKind::Custom("exec_history_retention".into()),
        marker.intent_id,
    );
    writer.delete(&intent).await.unwrap();
    writer.remove_timeout_index(&intent).await.unwrap();
}

async fn expire_workflow_history(
    writer: Arc<dyn StateStore>,
    reader: Arc<dyn StateStore>,
    recovered: &acteon_gateway::Gateway,
    clock: Arc<ManualClock>,
    execution_id: &str,
) {
    let events = writer
        .scan_keys(
            "history-contract",
            "tenant",
            KeyKind::Custom("exec_history".into()),
            Some(&format!("{execution_id}:")),
        )
        .await
        .unwrap();
    assert_eq!(events.len(), 3);
    clock
        .advance_to(Duration::from_secs(7 * 24 * 3600 + 1))
        .unwrap();
    // Backend TTL uses wall time; the gateway clock drives logical expiry of
    // the post-seal event even before physical deletion on another client.
    assert!(
        recovered
            .get_execution_history("history-contract", "tenant", execution_id)
            .await
            .unwrap()
            .events
            .iter()
            .all(|event| !matches!(
                event.event,
                acteon_core::ExecutionEventType::SearchAttributesUpserted { .. }
            ))
    );
    let mut cleanup = worker(reader, clock);
    for _ in 0..16 {
        cleanup.tick(BackgroundJob::PendingRepairs).await.unwrap();
    }
    for (canonical, _) in events {
        let id = canonical.splitn(4, ':').nth(3).unwrap();
        assert!(
            writer
                .get(&StateKey::new(
                    "history-contract",
                    "tenant",
                    KeyKind::Custom("exec_history".into()),
                    id
                ))
                .await
                .unwrap()
                .is_none()
        );
    }
}

#[tokio::test]
async fn memory_history_cleanup_contract() {
    let state = Arc::new(MemoryStateStore::new());
    contract(state.clone(), state).await;
}

#[cfg(feature = "redis")]
#[tokio::test]
#[ignore = "requires REDIS_URL"]
async fn redis_history_cleanup_contract() {
    use acteon_state_redis::{RedisConfig, RedisStateStore};
    let config = RedisConfig {
        url: std::env::var("REDIS_URL").unwrap(),
        prefix: format!("history-contract-{}", uuid::Uuid::new_v4()),
        ..Default::default()
    };
    contract(
        Arc::new(RedisStateStore::new(&config).unwrap()),
        Arc::new(RedisStateStore::new(&config).unwrap()),
    )
    .await;
}

#[cfg(feature = "postgres")]
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn postgres_history_cleanup_contract() {
    use acteon_state_postgres::{PostgresConfig, PostgresStateStore};
    let config = PostgresConfig {
        url: std::env::var("DATABASE_URL").unwrap(),
        table_prefix: format!("history_{}_", uuid::Uuid::new_v4().simple()),
        ..Default::default()
    };
    contract(
        Arc::new(PostgresStateStore::new(config.clone()).await.unwrap()),
        Arc::new(PostgresStateStore::new(config).await.unwrap()),
    )
    .await;
}

#[cfg(feature = "dynamodb")]
#[tokio::test]
#[ignore = "requires DYNAMODB_ENDPOINT and local AWS credentials"]
async fn dynamodb_history_cleanup_contract() {
    use acteon_state_dynamodb::{DynamoConfig, DynamoStateStore, build_client, create_table};
    use futures::FutureExt;
    let config = DynamoConfig {
        table_name: format!("history_contract_{}", uuid::Uuid::new_v4().simple()),
        endpoint_url: Some(std::env::var("DYNAMODB_ENDPOINT").unwrap()),
        ..Default::default()
    };
    let client = build_client(&config).await;
    create_table(&client, &config.table_name).await.unwrap();
    let result = std::panic::AssertUnwindSafe(contract(
        Arc::new(DynamoStateStore::new(&config).await.unwrap()),
        Arc::new(DynamoStateStore::new(&config).await.unwrap()),
    ))
    .catch_unwind()
    .await;
    client
        .delete_table()
        .table_name(&config.table_name)
        .send()
        .await
        .unwrap();
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}
