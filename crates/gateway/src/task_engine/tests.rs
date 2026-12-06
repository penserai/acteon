use std::{
    collections::HashMap,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use std::collections::BTreeMap;

use acteon_core::{
    DlqFailureKind, PushDeliveryDlqEntry, TaskPauseResolution, TaskPushNotificationConfig, TaskRole,
};

use super::*;
use acteon_core::{Artifact, TaskPart as Part, TaskRole as Role};
use acteon_state::testing::faults::{FaultStore, FaultTiming, ReadOperation, WriteOperation};
use acteon_state_memory::MemoryStateStore;

fn engine() -> TaskEngine {
    TaskEngine::new(Arc::new(MemoryStateStore::new()))
}

fn scope() -> TaskScope {
    TaskScope::new("agents", "demo")
}

fn sample_task(id: &str) -> Task {
    Task::new(id, "agents", "demo")
}

fn test_push_config(task: &Task, id: &str) -> TaskPushNotificationConfig {
    TaskPushNotificationConfig::new(
        id,
        &task.id,
        &task.namespace,
        &task.tenant,
        format!("https://{id}.example/a2a"),
    )
}

fn test_callback(task: &Task, acknowledged_sequence: u64) -> DurableTaskCallback {
    DurableTaskCallback::new(test_push_config(task, "callback"), acknowledged_sequence)
}

#[tokio::test]
async fn create_then_get_task() {
    let e = engine();
    e.create_task(sample_task("t1")).await.unwrap();
    let got = e.get_task(&scope(), "t1").await.unwrap().unwrap();
    assert_eq!(got.id, "t1");
    assert_eq!(got.status.state, TaskState::Submitted);
}

#[tokio::test]
async fn create_persists_private_versioned_envelope() {
    let state = Arc::new(MemoryStateStore::new());
    let e = TaskEngine::new(state.clone());
    e.create_task(sample_task("t1")).await.unwrap();

    let raw = state.get(&scope().task_key("t1")).await.unwrap().unwrap();
    let stored: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(stored["recordVersion"], 1);
    assert_eq!(stored["task"]["id"], "t1");
    assert_eq!(
        stored["delivery"],
        serde_json::json!({"legacyConfigScanComplete": true, "nextSequence": 0})
    );
    assert!(stored.get("id").is_none(), "Task must remain a projection");
}

#[tokio::test]
async fn create_commits_inline_callback_with_the_task() {
    let state = Arc::new(MemoryStateStore::new());
    let e = TaskEngine::new(state.clone());
    let task = sample_task("t1");
    let config = test_push_config(&task, "inline");
    e.create_task_with_push_configs(task, vec![config.clone()])
        .await
        .unwrap();

    assert_eq!(
        e.get_push_config(&scope(), "t1", "inline")
            .await
            .unwrap()
            .unwrap()
            .url,
        config.url
    );
    let record =
        DurableTaskRecord::decode(&state.get(&scope().task_key("t1")).await.unwrap().unwrap())
            .unwrap();
    assert_eq!(record.delivery.callbacks["inline"].acknowledged_sequence, 0);
}

#[tokio::test]
async fn callback_upsert_starts_at_tail_and_update_preserves_cursor_and_creation() {
    let state = Arc::new(MemoryStateStore::new());
    let e = TaskEngine::new(state.clone());
    let task = sample_task("t1");
    e.create_task(task.clone()).await.unwrap();
    e.transition_task(&scope(), "t1", TaskState::Working, None)
        .await
        .unwrap();

    let original = test_push_config(&task, "callback");
    let saved = e
        .upsert_push_config(&scope(), "t1", original.clone())
        .await
        .unwrap();
    let mut updated = original;
    updated.url = "https://replacement.example/a2a".into();
    updated.updated_at += chrono::Duration::seconds(1);
    let saved_update = e.upsert_push_config(&scope(), "t1", updated).await.unwrap();

    assert_eq!(saved_update.created_at, saved.created_at);
    assert_eq!(saved_update.url, "https://replacement.example/a2a");
    let record =
        DurableTaskRecord::decode(&state.get(&scope().task_key("t1")).await.unwrap().unwrap())
            .unwrap();
    assert_eq!(
        record.delivery.callbacks["callback"].acknowledged_sequence,
        1
    );
    assert_eq!(e.list_push_configs(&scope(), "t1").await.unwrap().len(), 1);
}

#[tokio::test]
async fn callback_delete_releases_its_delivery_retention_floor() {
    let state = Arc::new(MemoryStateStore::new());
    let e = TaskEngine::new(state.clone());
    let task = sample_task("t1");
    e.create_task_with_push_configs(task.clone(), vec![test_push_config(&task, "callback")])
        .await
        .unwrap();
    e.transition_task(&scope(), "t1", TaskState::Working, None)
        .await
        .unwrap();

    assert!(
        e.delete_push_config(&scope(), "t1", "callback")
            .await
            .unwrap()
    );
    assert!(
        e.get_push_config(&scope(), "t1", "callback")
            .await
            .unwrap()
            .is_none()
    );
    let record =
        DurableTaskRecord::decode(&state.get(&scope().task_key("t1")).await.unwrap().unwrap())
            .unwrap();
    assert!(record.delivery.events.is_empty());
    assert!(
        !e.delete_push_config(&scope(), "t1", "callback")
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn callback_capacity_bounds_the_task_envelope() {
    let e = engine();
    let task = sample_task("t1");
    e.create_task(task.clone()).await.unwrap();
    for index in 0..MAX_DURABLE_TASK_CALLBACKS {
        e.upsert_push_config(
            &scope(),
            "t1",
            test_push_config(&task, &format!("callback-{index}")),
        )
        .await
        .unwrap();
    }
    let error = e
        .upsert_push_config(&scope(), "t1", test_push_config(&task, "overflow"))
        .await
        .unwrap_err();
    assert!(matches!(error, TaskEngineError::PushConfigCapacityExceeded));
    assert_eq!(
        e.list_push_configs(&scope(), "t1").await.unwrap().len(),
        MAX_DURABLE_TASK_CALLBACKS
    );
}

#[tokio::test]
async fn callback_ready_hint_tracks_claim_retry_ack_and_repairs_loss() {
    let epoch = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
    let clock = Arc::new(acteon_time::ManualClock::new(epoch));
    let state = Arc::new(MemoryStateStore::new());
    let e = TaskEngine::new(state.clone()).with_clock(clock.clone());
    let task = Task::new_at("ready", "agents", "demo", epoch);
    e.create_task_with_push_configs(task.clone(), vec![test_push_config(&task, "callback")])
        .await
        .unwrap();
    let ready_key = scope().push_ready_key("ready");
    assert!(state.get(&ready_key).await.unwrap().is_none());

    e.transition_task(&scope(), "ready", TaskState::Working, None)
        .await
        .unwrap();
    let hint: TaskPushReadyHint =
        serde_json::from_str(&state.get(&ready_key).await.unwrap().expect("ready hint")).unwrap();
    assert_eq!(hint.task_id, "ready");
    assert_eq!(hint.ready_at, epoch);

    state.delete(&ready_key).await.unwrap();
    assert!(
        e.repair_push_ready_hint(&scope(), "ready")
            .await
            .unwrap()
            .is_some()
    );
    let claim = e
        .claim_push_delivery(
            &scope(),
            "ready",
            "callback",
            "worker",
            Duration::from_secs(30),
        )
        .await
        .unwrap()
        .unwrap();
    let leased: TaskPushReadyHint =
        serde_json::from_str(&state.get(&ready_key).await.unwrap().unwrap()).unwrap();
    assert_eq!(leased.ready_at, epoch + chrono::Duration::seconds(30));

    let retry_at = epoch + chrono::Duration::seconds(10);
    e.retry_push_delivery_at(&scope(), "ready", "callback", &claim.lease_id, retry_at)
        .await
        .unwrap();
    let retry: TaskPushReadyHint =
        serde_json::from_str(&state.get(&ready_key).await.unwrap().unwrap()).unwrap();
    assert_eq!(retry.ready_at, retry_at);

    clock.advance_to(Duration::from_secs(10)).unwrap();
    let retry_claim = e
        .claim_push_delivery(
            &scope(),
            "ready",
            "callback",
            "worker",
            Duration::from_secs(30),
        )
        .await
        .unwrap()
        .unwrap();
    e.acknowledge_push_delivery(&scope(), "ready", "callback", &retry_claim.lease_id)
        .await
        .unwrap();
    assert!(state.get(&ready_key).await.unwrap().is_none());
}

#[tokio::test]
async fn callback_ready_hint_repair_rejects_a_mismatched_task_row() {
    let state = Arc::new(MemoryStateStore::new());
    let e = TaskEngine::new(state.clone());
    let mismatched = Task::new("different", "agents", "demo");
    state
        .set(
            &scope().task_key("indexed"),
            &serde_json::to_string(&mismatched).unwrap(),
            None,
        )
        .await
        .unwrap();

    let error = e
        .repair_push_ready_hint(&scope(), "indexed")
        .await
        .unwrap_err();

    assert!(matches!(error, TaskEngineError::InvalidDurableRecord(_)));
    assert!(
        state
            .get(&scope().push_ready_key("indexed"))
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn callback_lease_fences_replicas_and_expired_acknowledgements() {
    let epoch = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
    let clock = Arc::new(acteon_time::ManualClock::new(epoch));
    let state = Arc::new(MemoryStateStore::new());
    let first = Arc::new(TaskEngine::new(state.clone()).with_clock(clock.clone()));
    let second = Arc::new(TaskEngine::new(state.clone()).with_clock(clock.clone()));
    let task = Task::new_at("t1", "agents", "demo", epoch);
    first
        .create_task_with_push_configs(task.clone(), vec![test_push_config(&task, "callback")])
        .await
        .unwrap();
    first
        .transition_task(&scope(), "t1", TaskState::Working, None)
        .await
        .unwrap();

    let a = first.clone();
    let b = second.clone();
    let (left, right) = tokio::join!(
        async move {
            a.claim_push_delivery(
                &scope(),
                "t1",
                "callback",
                "worker-a",
                Duration::from_secs(5),
            )
            .await
            .unwrap()
        },
        async move {
            b.claim_push_delivery(
                &scope(),
                "t1",
                "callback",
                "worker-b",
                Duration::from_secs(5),
            )
            .await
            .unwrap()
        }
    );
    assert!(left.is_some() ^ right.is_some());
    let original = left.or(right).unwrap();
    assert_eq!(original.sequence, 1);
    assert_eq!(original.attempt, 1);
    let mut in_flight_update = original.config.clone();
    in_flight_update.url = "https://updated.example/hook".into();
    assert!(matches!(
        first
            .upsert_push_config(&scope(), "t1", in_flight_update)
            .await,
        Err(TaskEngineError::PushConfigDeliveryInFlight)
    ));

    clock.advance_to(Duration::from_secs(5)).unwrap();
    let takeover = second
        .claim_push_delivery(
            &scope(),
            "t1",
            "callback",
            "worker-c",
            Duration::from_secs(5),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(takeover.sequence, original.sequence);
    assert_eq!(takeover.event_id, original.event_id);
    assert_eq!(takeover.attempt, 2);
    assert!(matches!(
        first
            .acknowledge_push_delivery(&scope(), "t1", "callback", &original.lease_id,)
            .await,
        Err(TaskEngineError::PushDeliveryLeaseLost)
    ));
    second
        .acknowledge_push_delivery(&scope(), "t1", "callback", &takeover.lease_id)
        .await
        .unwrap();
    assert!(
        first
            .claim_push_delivery(
                &scope(),
                "t1",
                "callback",
                "worker-a",
                Duration::from_secs(5),
            )
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn callback_retry_and_dead_letter_survive_engine_replacement() {
    let epoch = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
    let clock = Arc::new(acteon_time::ManualClock::new(epoch));
    let state = Arc::new(MemoryStateStore::new());
    let engine = TaskEngine::new(state.clone()).with_clock(clock.clone());
    let task = Task::new_at("t1", "agents", "demo", epoch);
    engine
        .create_task_with_push_configs(task.clone(), vec![test_push_config(&task, "callback")])
        .await
        .unwrap();
    engine
        .transition_task(&scope(), "t1", TaskState::Working, None)
        .await
        .unwrap();
    let claim = engine
        .claim_push_delivery(
            &scope(),
            "t1",
            "callback",
            "worker-a",
            Duration::from_secs(30),
        )
        .await
        .unwrap()
        .unwrap();
    engine
        .retry_push_delivery_at(
            &scope(),
            "t1",
            "callback",
            &claim.lease_id,
            epoch + chrono::Duration::seconds(10),
        )
        .await
        .unwrap();

    let replacement = TaskEngine::new(state).with_clock(clock.clone());
    assert!(
        replacement
            .claim_push_delivery(
                &scope(),
                "t1",
                "callback",
                "worker-b",
                Duration::from_secs(30),
            )
            .await
            .unwrap()
            .is_none()
    );
    clock.advance_to(Duration::from_secs(10)).unwrap();
    let retry = replacement
        .claim_push_delivery(
            &scope(),
            "t1",
            "callback",
            "worker-b",
            Duration::from_secs(30),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(retry.sequence, claim.sequence);
    assert_eq!(retry.attempt, 2);
    let entry = replacement
        .dead_letter_push_delivery(
            &scope(),
            "t1",
            "callback",
            &retry.lease_id,
            DlqFailureKind::Exhausted,
            "HTTP 503",
        )
        .await
        .unwrap();
    assert_eq!(entry.attempts, 2);
    assert_eq!(entry.failure_kind, DlqFailureKind::Exhausted);
    assert_eq!(entry.sequence, Some(retry.sequence));
    assert_eq!(entry.event_id.as_deref(), Some(retry.event_id.as_str()));
    assert_eq!(
        replacement
            .list_push_dead_letters(&scope(), "t1")
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(
        replacement
            .claim_push_delivery(
                &scope(),
                "t1",
                "callback",
                "worker-c",
                Duration::from_secs(30),
            )
            .await
            .unwrap()
            .is_none()
    );

    let mut updated = replacement
        .get_push_config(&scope(), "t1", "callback")
        .await
        .unwrap()
        .unwrap();
    updated.url = "https://repaired.example/hook".into();
    replacement
        .upsert_push_config(&scope(), "t1", updated)
        .await
        .unwrap();
    assert!(
        replacement
            .claim_push_delivery(
                &scope(),
                "t1",
                "callback",
                "worker-c",
                Duration::from_secs(30),
            )
            .await
            .unwrap()
            .is_none()
    );

    replacement
        .resolve_push_dead_letter(&scope(), "t1", &entry.id, PushDeadLetterResolution::Retry)
        .await
        .unwrap();
    let replay = replacement
        .claim_push_delivery(
            &scope(),
            "t1",
            "callback",
            "worker-c",
            Duration::from_secs(30),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(replay.sequence, retry.sequence);
    assert_eq!(replay.event_id, retry.event_id);
    assert_eq!(replay.attempt, 1);
    assert_eq!(replay.config.url, "https://repaired.example/hook");
    let discarded = replacement
        .dead_letter_push_delivery(
            &scope(),
            "t1",
            "callback",
            &replay.lease_id,
            DlqFailureKind::Terminal,
            "HTTP 410",
        )
        .await
        .unwrap();
    replacement
        .resolve_push_dead_letter(
            &scope(),
            "t1",
            &discarded.id,
            PushDeadLetterResolution::Discard,
        )
        .await
        .unwrap();
    assert!(
        replacement
            .claim_push_delivery(
                &scope(),
                "t1",
                "callback",
                "worker-d",
                Duration::from_secs(30),
            )
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn deleting_a_blocked_callback_preserves_resolvable_dead_letter_evidence() {
    let e = engine();
    let task = sample_task("blocked-delete");
    e.create_task_with_push_configs(task.clone(), vec![test_push_config(&task, "callback")])
        .await
        .unwrap();
    e.transition_task(&scope(), "blocked-delete", TaskState::Working, None)
        .await
        .unwrap();
    let claim = e
        .claim_push_delivery(
            &scope(),
            "blocked-delete",
            "callback",
            "worker",
            Duration::from_secs(30),
        )
        .await
        .unwrap()
        .unwrap();
    let entry = e
        .dead_letter_push_delivery(
            &scope(),
            "blocked-delete",
            "callback",
            &claim.lease_id,
            DlqFailureKind::Terminal,
            "HTTP 410",
        )
        .await
        .unwrap();

    assert!(
        e.delete_push_config(&scope(), "blocked-delete", "callback")
            .await
            .unwrap()
    );
    assert_eq!(
        e.list_push_dead_letters(&scope(), "blocked-delete")
            .await
            .unwrap()
            .len(),
        1
    );
    e.resolve_push_dead_letter(
        &scope(),
        "blocked-delete",
        &entry.id,
        PushDeadLetterResolution::Discard,
    )
    .await
    .unwrap();
    assert!(
        e.list_push_dead_letters(&scope(), "blocked-delete")
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn legacy_dead_letter_import_is_idempotent_and_detects_conflicts() {
    let e = engine();
    e.create_task(sample_task("legacy-dlq")).await.unwrap();
    let now = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
    let entry = PushDeliveryDlqEntry::new_at(
        uuid::Uuid::now_v7().to_string(),
        "callback",
        "legacy-dlq",
        "agents",
        "demo",
        "https://callback.example/a2a",
        DlqFailureKind::Terminal,
        "HTTP 410",
        1,
        r#"{"legacy":true}"#.into(),
        now,
    );

    assert_eq!(
        e.import_legacy_push_dead_letters(&scope(), "legacy-dlq", vec![entry.clone()])
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        e.import_legacy_push_dead_letters(&scope(), "legacy-dlq", vec![entry.clone()])
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        e.list_push_dead_letters(&scope(), "legacy-dlq")
            .await
            .unwrap(),
        vec![entry.clone()]
    );

    let mut conflicting = entry;
    conflicting.last_error = "different evidence".into();
    let error = e
        .import_legacy_push_dead_letters(&scope(), "legacy-dlq", vec![conflicting])
        .await
        .unwrap_err();
    assert!(matches!(error, TaskEngineError::InvalidDurableRecord(_)));
}

#[tokio::test]
async fn legacy_callback_import_is_one_time_and_envelope_wins_stale_replay() {
    let state = Arc::new(MemoryStateStore::new());
    let e = TaskEngine::new(state.clone());
    let task = sample_task("legacy");
    state
        .set(
            &scope().task_key("legacy"),
            &serde_json::to_string(&task).unwrap(),
            None,
        )
        .await
        .unwrap();
    assert!(
        !e.push_config_migration_complete(&scope(), "legacy")
            .await
            .unwrap()
    );
    let legacy = test_push_config(&task, "callback");
    e.import_legacy_push_configs(&scope(), "legacy", vec![legacy])
        .await
        .unwrap();
    assert!(
        e.push_config_migration_complete(&scope(), "legacy")
            .await
            .unwrap()
    );

    let mut current = e
        .get_push_config(&scope(), "legacy", "callback")
        .await
        .unwrap()
        .unwrap();
    current.url = "https://current.example/a2a".into();
    current.updated_at += chrono::Duration::seconds(1);
    e.upsert_push_config(&scope(), "legacy", current)
        .await
        .unwrap();
    let stale = test_push_config(&task, "callback");
    let configs = e
        .import_legacy_push_configs(&scope(), "legacy", vec![stale])
        .await
        .unwrap();
    assert_eq!(configs[0].url, "https://current.example/a2a");
}

#[tokio::test]
async fn legacy_callback_cutover_reconciles_owned_rows_and_preserves_native_edits() {
    let state = Arc::new(MemoryStateStore::new());
    let e = TaskEngine::new(state.clone());
    let task = sample_task("legacy-cutover");
    state
        .set(
            &scope().task_key(&task.id),
            &serde_json::to_string(&task).unwrap(),
            None,
        )
        .await
        .unwrap();
    let imported = ["updated", "deleted", "native-edit", "native-delete"]
        .map(|id| test_push_config(&task, id))
        .to_vec();
    e.import_legacy_push_configs(&scope(), &task.id, imported.clone())
        .await
        .unwrap();

    let mut native_edit = imported[2].clone();
    native_edit.url = "https://native.example/a2a".into();
    native_edit.updated_at += chrono::Duration::seconds(1);
    e.upsert_push_config(&scope(), &task.id, native_edit.clone())
        .await
        .unwrap();
    assert!(
        e.delete_push_config(&scope(), &task.id, "native-delete")
            .await
            .unwrap()
    );
    let native_only = test_push_config(&task, "native-only");
    e.upsert_push_config(&scope(), &task.id, native_only.clone())
        .await
        .unwrap();

    let mut old_writer_update = imported[0].clone();
    old_writer_update.url = "https://old-writer.example/a2a".into();
    old_writer_update.updated_at += chrono::Duration::seconds(2);
    let late_create = test_push_config(&task, "late-create");
    let configs = e
        .finalize_legacy_push_configs(
            &scope(),
            &task.id,
            vec![
                old_writer_update.clone(),
                imported[2].clone(),
                imported[3].clone(),
                late_create.clone(),
            ],
        )
        .await
        .unwrap();
    let by_id = configs
        .into_iter()
        .map(|config| (config.id.clone(), config))
        .collect::<BTreeMap<_, _>>();

    assert_eq!(by_id["updated"].url, old_writer_update.url);
    assert!(!by_id.contains_key("deleted"));
    assert_eq!(by_id["native-edit"].url, native_edit.url);
    assert!(!by_id.contains_key("native-delete"));
    assert_eq!(by_id["native-only"].url, native_only.url);
    assert_eq!(by_id["late-create"].url, late_create.url);
    let raw = state
        .get(&scope().task_key(&task.id))
        .await
        .unwrap()
        .unwrap();
    let record = DurableTaskRecord::decode(&raw).unwrap();
    assert!(record.delivery.legacy_config_imports.is_empty());
    assert!(record.delivery.legacy_config_native_overrides.is_empty());
}

#[tokio::test]
async fn legacy_raw_task_migrates_on_first_successful_mutation() {
    let state = Arc::new(MemoryStateStore::new());
    let e = TaskEngine::new(state.clone());
    let task = sample_task("legacy");
    state
        .set(
            &scope().task_key("legacy"),
            &serde_json::to_string(&task).unwrap(),
            None,
        )
        .await
        .unwrap();

    assert_eq!(
        e.get_task(&scope(), "legacy")
            .await
            .unwrap()
            .unwrap()
            .status
            .state,
        TaskState::Submitted
    );
    e.transition_task(&scope(), "legacy", TaskState::Working, None)
        .await
        .unwrap();

    let raw = state
        .get(&scope().task_key("legacy"))
        .await
        .unwrap()
        .unwrap();
    let stored: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(stored["recordVersion"], 1);
    assert_eq!(stored["task"]["status"]["state"], "working");
}

#[tokio::test]
async fn durable_envelope_rejects_unknown_fields_and_versions() {
    let state = Arc::new(MemoryStateStore::new());
    let e = TaskEngine::new(state.clone());
    let key = scope().task_key("t1");
    let task = sample_task("t1");
    state
        .set(
            &key,
            &serde_json::json!({
                "recordVersion": 1,
                "task": task,
                "delivery": {},
                "unrecognized": true
            })
            .to_string(),
            None,
        )
        .await
        .unwrap();
    assert!(matches!(
        e.get_task(&scope(), "t1").await,
        Err(TaskEngineError::Serde(_))
    ));

    state
        .set(
            &key,
            &serde_json::json!({
                "recordVersion": 2,
                "task": sample_task("t1"),
                "delivery": {}
            })
            .to_string(),
            None,
        )
        .await
        .unwrap();
    assert!(matches!(
        e.get_task(&scope(), "t1").await,
        Err(TaskEngineError::UnsupportedRecordVersion(2))
    ));
}

#[tokio::test]
async fn transition_commits_the_protocol_event_in_the_same_task_record() {
    let state = Arc::new(MemoryStateStore::new());
    let e = TaskEngine::new(state.clone());
    e.create_task(sample_task("t1")).await.unwrap();
    let message = TaskMessage::text("working", TaskRole::Agent, "accepted");
    e.transition_task(&scope(), "t1", TaskState::Working, Some(message))
        .await
        .unwrap();

    let raw = state.get(&scope().task_key("t1")).await.unwrap().unwrap();
    let record = DurableTaskRecord::decode(&raw).unwrap();
    assert_eq!(record.task.status.state, TaskState::Working);
    assert_eq!(record.delivery.next_sequence, 1);
    assert_eq!(record.delivery.events.len(), 1);
    let event = &record.delivery.events[0];
    assert_eq!(event.sequence, 1);
    assert_eq!(event.payload["statusUpdate"]["taskId"], "t1");
    assert_eq!(
        event.payload["statusUpdate"]["status"]["state"],
        "TASK_STATE_WORKING"
    );
    assert_eq!(
        event.payload["statusUpdate"]["status"]["message"]["role"],
        "ROLE_AGENT"
    );
}

#[tokio::test]
async fn delivery_log_backpressure_keeps_the_task_mutation_atomic() {
    let state = Arc::new(MemoryStateStore::new());
    let e = TaskEngine::new(state.clone());
    let task = sample_task("t1");
    let mut record = DurableTaskRecord::new(task.clone());
    record
        .delivery
        .callbacks
        .insert("callback".into(), test_callback(&task, 0));
    for _ in 0..MAX_DURABLE_TASK_EVENTS {
        record
            .delivery
            .append(
                uuid::Uuid::now_v7().to_string(),
                task.status.timestamp,
                project_task_status_push_payload(&task, task.status.state, task.status.timestamp)
                    .unwrap(),
            )
            .unwrap();
    }
    state
        .set(&scope().task_key("t1"), &record.encode().unwrap(), None)
        .await
        .unwrap();

    assert!(matches!(
        e.transition_task(&scope(), "t1", TaskState::Working, None)
            .await,
        Err(TaskEngineError::DeliveryLogFull)
    ));
    let raw = state.get(&scope().task_key("t1")).await.unwrap().unwrap();
    let retained = DurableTaskRecord::decode(&raw).unwrap();
    assert_eq!(retained.task.status.state, TaskState::Submitted);
    assert_eq!(retained.delivery.events.len(), MAX_DURABLE_TASK_EVENTS);
    assert_eq!(
        retained.delivery.next_sequence,
        MAX_DURABLE_TASK_EVENTS as u64
    );
}

#[tokio::test]
async fn acknowledged_delivery_prefix_prunes_before_the_next_atomic_append() {
    let state = Arc::new(MemoryStateStore::new());
    let e = TaskEngine::new(state.clone());
    let task = sample_task("t1");
    let mut record = DurableTaskRecord::new(task.clone());
    record
        .delivery
        .callbacks
        .insert("callback".into(), test_callback(&task, 0));
    for _ in 0..MAX_DURABLE_TASK_EVENTS {
        record
            .delivery
            .append(
                uuid::Uuid::now_v7().to_string(),
                task.status.timestamp,
                project_task_status_push_payload(&task, task.status.state, task.status.timestamp)
                    .unwrap(),
            )
            .unwrap();
    }
    record
        .delivery
        .callbacks
        .get_mut("callback")
        .unwrap()
        .acknowledged_sequence = 128;
    state
        .set(&scope().task_key("t1"), &record.encode().unwrap(), None)
        .await
        .unwrap();

    e.transition_task(&scope(), "t1", TaskState::Working, None)
        .await
        .unwrap();
    let raw = state.get(&scope().task_key("t1")).await.unwrap().unwrap();
    let retained = DurableTaskRecord::decode(&raw).unwrap();
    assert_eq!(retained.delivery.next_sequence, 257);
    assert_eq!(retained.delivery.events.first().unwrap().sequence, 129);
    assert_eq!(retained.delivery.events.last().unwrap().sequence, 257);
}

#[tokio::test]
async fn cas_conflict_retries_without_duplicating_the_delivery_event() {
    let inner = Arc::new(MemoryStateStore::new());
    let inner_store: Arc<dyn StateStore> = inner.clone();
    let faults = Arc::new(FaultStore::new(inner_store));
    let e = TaskEngine::new(faults.clone());
    e.create_task(sample_task("t1")).await.unwrap();
    let (read_reached, resume_read) = faults
        .pause_next_read(
            KeyKind::A2aTask,
            ReadOperation::GetVersioned,
            FaultTiming::After,
        )
        .unwrap();
    let transition = tokio::spawn({
        let e = e.clone();
        async move {
            e.transition_task(&scope(), "t1", TaskState::Working, None)
                .await
        }
    });
    read_reached.await.unwrap();
    TaskEngine::new(inner.clone())
        .record_progress(&scope(), "t1")
        .await
        .unwrap();
    resume_read.send(()).unwrap();
    transition.await.unwrap().unwrap();

    let raw = inner.get(&scope().task_key("t1")).await.unwrap().unwrap();
    let record = DurableTaskRecord::decode(&raw).unwrap();
    assert_eq!(record.delivery.next_sequence, 1);
    assert_eq!(record.delivery.events.len(), 1);
    assert_eq!(record.delivery.events[0].sequence, 1);
}

#[tokio::test]
async fn ordered_delivery_log_survives_engine_replacement() {
    let state = Arc::new(MemoryStateStore::new());
    let key = scope().task_key("t1");
    TaskEngine::new(state.clone())
        .create_task(sample_task("t1"))
        .await
        .unwrap();
    TaskEngine::new(state.clone())
        .transition_task(&scope(), "t1", TaskState::Working, None)
        .await
        .unwrap();
    let mut record = DurableTaskRecord::decode(&state.get(&key).await.unwrap().unwrap()).unwrap();
    record
        .delivery
        .callbacks
        .insert("callback".into(), test_callback(&record.task, 0));
    state
        .set(&key, &record.encode().unwrap(), None)
        .await
        .unwrap();

    TaskEngine::new(state.clone())
        .transition_task(&scope(), "t1", TaskState::Completed, None)
        .await
        .unwrap();
    let record = DurableTaskRecord::decode(&state.get(&key).await.unwrap().unwrap()).unwrap();
    assert_eq!(record.delivery.next_sequence, 2);
    assert_eq!(
        record
            .delivery
            .events
            .iter()
            .map(|event| event.sequence)
            .collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert_ne!(
        record.delivery.events[0].event_id,
        record.delivery.events[1].event_id
    );
    assert_eq!(
        record.delivery.events[1].payload["statusUpdate"]["status"]["state"],
        "TASK_STATE_COMPLETED"
    );
}

#[tokio::test]
async fn create_rejects_duplicate_id() {
    let e = engine();
    e.create_task(sample_task("t1")).await.unwrap();
    let err = e.create_task(sample_task("t1")).await.unwrap_err();
    assert!(matches!(err, TaskEngineError::AlreadyExists(_)));
}

#[tokio::test]
async fn create_validates_payload() {
    let e = engine();
    let mut bad = sample_task("t1");
    bad.id = "bad/id".into();
    let err = e.create_task(bad).await.unwrap_err();
    assert!(matches!(err, TaskEngineError::Validation(_)));
}

#[tokio::test]
async fn get_returns_none_for_missing() {
    assert!(
        engine()
            .get_task(&scope(), "missing")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn list_returns_all_in_scope() {
    let e = engine();
    e.create_task(sample_task("t1")).await.unwrap();
    e.create_task(sample_task("t2")).await.unwrap();
    let all = e.list_tasks(&scope()).await.unwrap();
    assert_eq!(all.len(), 2);
    let mut ids: Vec<_> = all.iter().map(|t| t.id.clone()).collect();
    ids.sort();
    assert_eq!(ids, vec!["t1".to_string(), "t2".to_string()]);
}

#[tokio::test]
async fn migration_inventory_pages_and_validates_canonical_task_identity() {
    let state = Arc::new(MemoryStateStore::new());
    let e = TaskEngine::new(state.clone());
    for index in 0..501 {
        e.create_task(sample_task(&format!("task-{index:03}")))
            .await
            .unwrap();
    }
    let refs = e.list_all_task_refs().await.unwrap();
    assert_eq!(refs.len(), 501);
    assert_eq!(refs.first().unwrap().1, "task-000");
    assert_eq!(refs.last().unwrap().1, "task-500");

    let wrong_key = scope().task_key("wrong-key");
    state
        .set(
            &wrong_key,
            &serde_json::to_string(&sample_task("actual-id")).unwrap(),
            None,
        )
        .await
        .unwrap();
    assert!(matches!(
        e.list_all_task_refs().await,
        Err(TaskEngineError::InvalidDurableRecord(_))
    ));
}

#[tokio::test]
async fn transition_persists_new_state() {
    let e = engine();
    e.create_task(sample_task("t1")).await.unwrap();
    let updated = e
        .transition_task(&scope(), "t1", TaskState::Working, None)
        .await
        .unwrap();
    assert_eq!(updated.status.state, TaskState::Working);
    let reloaded = e.get_task(&scope(), "t1").await.unwrap().unwrap();
    assert_eq!(reloaded.status.state, TaskState::Working);
}

#[tokio::test]
async fn transition_rejects_illegal_state() {
    let e = engine();
    e.create_task(sample_task("t1")).await.unwrap();
    // Submitted -> Completed is illegal.
    let err = e
        .transition_task(&scope(), "t1", TaskState::Completed, None)
        .await
        .unwrap_err();
    assert!(matches!(err, TaskEngineError::Validation(_)));
    // State unchanged.
    let reloaded = e.get_task(&scope(), "t1").await.unwrap().unwrap();
    assert_eq!(reloaded.status.state, TaskState::Submitted);
}

#[tokio::test]
async fn transition_on_missing_task_errors() {
    let err = engine()
        .transition_task(&scope(), "missing", TaskState::Working, None)
        .await
        .unwrap_err();
    assert!(matches!(err, TaskEngineError::NotFound(_)));
}

#[tokio::test]
async fn append_history_persists_message() {
    let e = engine();
    e.create_task(sample_task("t1")).await.unwrap();
    let m = TaskMessage::text("m1", Role::User, "hello");
    let updated = e.append_history(&scope(), "t1", m).await.unwrap();
    assert_eq!(updated.history.len(), 1);
}

#[tokio::test]
async fn append_history_is_idempotent_on_message_id() {
    let e = engine();
    e.create_task(sample_task("t1")).await.unwrap();
    let m = TaskMessage::text("m-once", Role::User, "hi");
    e.append_history(&scope(), "t1", m.clone()).await.unwrap();
    // Re-submit with same messageId — should be a no-op.
    let again = e.append_history(&scope(), "t1", m).await.unwrap();
    assert_eq!(again.history.len(), 1);
}

#[tokio::test]
async fn apply_artifact_update_inserts_new_artifact() {
    let e = engine();
    e.create_task(sample_task("t1")).await.unwrap();
    let ev = TaskArtifactUpdateEvent::single_shot(
        "t1",
        Artifact::new("art-1", vec![Part::text("output")]),
    );
    let updated = e.apply_artifact_update(&scope(), ev).await.unwrap();
    assert_eq!(updated.artifacts.len(), 1);
    assert_eq!(updated.artifacts[0].artifact_id, "art-1");
}

#[tokio::test]
async fn apply_artifact_update_appends_on_subsequent_chunk() {
    let e = engine();
    e.create_task(sample_task("t1")).await.unwrap();
    // First chunk: replace (default for chunk_index 0).
    e.apply_artifact_update(
        &scope(),
        TaskArtifactUpdateEvent::chunk(
            "t1",
            Artifact::new("art-1", vec![Part::text("a")]),
            0,
            false,
        ),
    )
    .await
    .unwrap();
    // Second chunk: append.
    let updated = e
        .apply_artifact_update(
            &scope(),
            TaskArtifactUpdateEvent::chunk(
                "t1",
                Artifact::new("art-1", vec![Part::text("b")]),
                1,
                true,
            ),
        )
        .await
        .unwrap();
    assert_eq!(updated.artifacts.len(), 1);
    assert_eq!(updated.artifacts[0].parts.len(), 2);
}

#[tokio::test]
async fn apply_artifact_update_validates_event() {
    let e = engine();
    e.create_task(sample_task("t1")).await.unwrap();
    let mut bad =
        TaskArtifactUpdateEvent::single_shot("t1", Artifact::new("art-1", vec![Part::text("x")]));
    bad.chunk_index = Some(-1);
    let err = e.apply_artifact_update(&scope(), bad).await.unwrap_err();
    assert!(matches!(err, TaskEngineError::Validation(_)));
}

#[tokio::test]
async fn apply_artifact_update_rejects_update_after_last_chunk() {
    // A lastChunk = true envelope closes the artifact stream; any
    // further update for that artifactId is rejected.
    let e = engine();
    e.create_task(sample_task("t1")).await.unwrap();
    e.apply_artifact_update(
        &scope(),
        TaskArtifactUpdateEvent::chunk(
            "t1",
            Artifact::new("art-1", vec![Part::text("a")]),
            0,
            true,
        ),
    )
    .await
    .unwrap();
    let err = e
        .apply_artifact_update(
            &scope(),
            TaskArtifactUpdateEvent::single_shot(
                "t1",
                Artifact::new("art-1", vec![Part::text("b")]),
            ),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, TaskEngineError::Validation(_)));
}

#[tokio::test]
async fn apply_artifact_update_rejects_out_of_order_chunk() {
    // chunkIndex must advance by exactly one; a gap is rejected.
    let e = engine();
    e.create_task(sample_task("t1")).await.unwrap();
    e.apply_artifact_update(
        &scope(),
        TaskArtifactUpdateEvent::chunk(
            "t1",
            Artifact::new("art-1", vec![Part::text("a")]),
            0,
            false,
        ),
    )
    .await
    .unwrap();
    let err = e
        .apply_artifact_update(
            &scope(),
            TaskArtifactUpdateEvent::chunk(
                "t1",
                Artifact::new("art-1", vec![Part::text("c")]),
                2,
                false,
            ),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, TaskEngineError::Validation(_)));
}

#[tokio::test]
async fn record_progress_bumps_last_progress_at() {
    let e = engine();
    let mut t = sample_task("t1");
    let original = Utc::now() - chrono::Duration::seconds(10);
    t.last_progress_at = Some(original);
    e.create_task(t).await.unwrap();
    let updated = e.record_progress(&scope(), "t1").await.unwrap();
    assert!(updated.last_progress_at.unwrap() > original);
}

#[tokio::test]
async fn set_pending_approval_stamps_id() {
    let e = engine();
    e.create_task(sample_task("t1")).await.unwrap();
    let updated = e
        .set_pending_approval(&scope(), "t1", "appr-42".into())
        .await
        .unwrap();
    assert_eq!(updated.pending_approval_id.as_deref(), Some("appr-42"));
}

// Concurrency: four writers race the same Submitted -> Working
// transition. The CAS loop must serialize them so exactly one
// commit lands; the losers re-read the now-Working task and fail
// the transition legitimately (not via CAS exhaustion).
#[tokio::test]
async fn cas_retry_handles_concurrent_writers() {
    let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let e = TaskEngine::new(store.clone());
    e.create_task(sample_task("t1")).await.unwrap();

    // Spawn 4 concurrent transitions from Submitted -> Working.
    // All but one should error with IllegalTransition (since the
    // first arriver moves to Working and the rest can't repeat),
    // but none should be a NotFound or CasExhausted.
    let mut handles = Vec::new();
    for _ in 0..4 {
        let e2 = e.clone();
        handles.push(tokio::spawn(async move {
            e2.transition_task(&scope(), "t1", TaskState::Working, None)
                .await
        }));
    }
    let mut ok = 0;
    let mut illegal = 0;
    for h in handles {
        match h.await.unwrap() {
            Ok(_) => ok += 1,
            Err(TaskEngineError::Validation(_)) => illegal += 1,
            Err(e) => panic!("unexpected error: {e}"),
        }
    }
    assert_eq!(ok, 1);
    assert_eq!(illegal, 3);
}

// Scoped wrapper sanity check.
#[tokio::test]
async fn scoped_engine_dispatch() {
    let e = engine();
    let s = ScopedTaskEngine::new(e, scope());
    s.create(sample_task("t1")).await.unwrap();
    let got = s.get("t1").await.unwrap().unwrap();
    assert_eq!(got.id, "t1");
    s.transition("t1", TaskState::Working, None).await.unwrap();
    assert_eq!(s.list().await.unwrap().len(), 1);
}

// --- Reference-graph validation ---

/// Create a task that optionally references one other task via a
/// single history message.
async fn create_with_ref(e: &TaskEngine, id: &str, refs_to: Option<&str>) {
    let mut t = sample_task(id);
    if let Some(r) = refs_to {
        let mut m = TaskMessage::text(format!("{id}-msg"), Role::Agent, "x");
        m.reference_task_ids = vec![r.to_string()];
        t.history.push(m);
    }
    e.create_task(t).await.unwrap();
}

#[tokio::test]
async fn reference_to_existing_task_ok() {
    let e = engine();
    create_with_ref(&e, "target", None).await;
    create_with_ref(&e, "citing", Some("target")).await;
    assert!(e.get_task(&scope(), "citing").await.unwrap().is_some());
}

#[tokio::test]
async fn reference_to_missing_task_is_dead_end_ok() {
    // Citing a task that doesn't exist locally is allowed — it may
    // have been deleted or live in another system. Dead end, not
    // an error.
    let e = engine();
    create_with_ref(&e, "citing", Some("ghost")).await;
    assert!(e.get_task(&scope(), "citing").await.unwrap().is_some());
}

#[tokio::test]
async fn reference_self_loop_rejected_as_validation() {
    // A 1-hop self-reference is caught by `validate_in_task`
    // before the graph walk runs — surfaces as Validation.
    let e = engine();
    create_with_ref(&e, "solo", None).await;
    let mut m = TaskMessage::text("self-msg", Role::Agent, "x");
    m.reference_task_ids = vec!["solo".into()];
    let err = e.append_history(&scope(), "solo", m).await.unwrap_err();
    assert!(matches!(err, TaskEngineError::Validation(_)));
}

#[tokio::test]
async fn reference_direct_cycle_rejected() {
    let e = engine();
    create_with_ref(&e, "a", None).await;
    create_with_ref(&e, "b", Some("a")).await; // b -> a
    // Appending a -> b closes the cycle a -> b -> a.
    let mut m = TaskMessage::text("a-cycle", Role::Agent, "x");
    m.reference_task_ids = vec!["b".into()];
    let err = e.append_history(&scope(), "a", m).await.unwrap_err();
    assert!(matches!(err, TaskEngineError::ReferenceCycle { .. }));
}

/// Phase 5 adversarial: a four-hop cycle that closes via the
/// new edge. The two-hop case above proves direct-cycle
/// detection works; this proves the BFS walks deep enough to
/// catch a cycle that only forms when the chain closes back to
/// its root through several intermediaries.
#[tokio::test]
async fn reference_four_hop_cycle_rejected() {
    let e = engine();
    // Build a chain a -> b -> c -> d (no cycle yet).
    create_with_ref(&e, "a", None).await;
    create_with_ref(&e, "b", Some("a")).await;
    create_with_ref(&e, "c", Some("b")).await;
    create_with_ref(&e, "d", Some("c")).await;
    // Append d -> a from a side, closing the loop a -> b -> c -> d -> a.
    let mut m = TaskMessage::text("a-loop4", Role::Agent, "close");
    m.reference_task_ids = vec!["d".into()];
    let err = e.append_history(&scope(), "a", m).await.unwrap_err();
    assert!(
        matches!(err, TaskEngineError::ReferenceCycle { .. }),
        "expected ReferenceCycle, got {err:?}"
    );
}

/// Phase 5 adversarial: a cycle that is reachable only via one
/// branch of a branching reference graph. The first branch is
/// acyclic; the second branch closes the loop. The walker must
/// not declare the graph safe after seeing the first acyclic
/// branch.
#[tokio::test]
async fn reference_branching_graph_with_cycle_rejected() {
    let e = engine();
    // Acyclic branch:  a -> x -> y
    create_with_ref(&e, "a", None).await;
    create_with_ref(&e, "x", Some("a")).await;
    create_with_ref(&e, "y", Some("x")).await;
    // Cycle branch:    a -> p -> a
    create_with_ref(&e, "p", Some("a")).await;
    // Now append a message on `a` that references BOTH y and p.
    // The walker has to discover that the p edge closes back to
    // a — the y edge is a safe distraction.
    let mut m = TaskMessage::text("a-branch", Role::Agent, "x");
    m.reference_task_ids = vec!["y".into(), "p".into()];
    let err = e.append_history(&scope(), "a", m).await.unwrap_err();
    assert!(matches!(err, TaskEngineError::ReferenceCycle { .. }));
}

#[tokio::test]
async fn reference_depth_at_limit_ok() {
    // Chain exactly MAX_REFERENCE_DEPTH (5) hops from the root.
    let e = engine();
    create_with_ref(&e, "d5", None).await;
    create_with_ref(&e, "d4", Some("d5")).await;
    create_with_ref(&e, "d3", Some("d4")).await;
    create_with_ref(&e, "d2", Some("d3")).await;
    create_with_ref(&e, "d1", Some("d2")).await;
    // root5 -> d1 -> d2 -> d3 -> d4 -> d5 : d5 sits at depth 5.
    create_with_ref(&e, "root5", Some("d1")).await;
    assert!(e.get_task(&scope(), "root5").await.unwrap().is_some());
}

#[tokio::test]
async fn reference_depth_exceeded_rejected() {
    let e = engine();
    create_with_ref(&e, "t6", None).await;
    create_with_ref(&e, "t5", Some("t6")).await;
    create_with_ref(&e, "t4", Some("t5")).await;
    create_with_ref(&e, "t3", Some("t4")).await;
    create_with_ref(&e, "t2", Some("t3")).await;
    create_with_ref(&e, "t1", Some("t2")).await; // chain t1..t6, 5 deep
    // t0 -> t1 pushes t6 to depth 6.
    let mut t0 = sample_task("t0");
    let mut m = TaskMessage::text("t0-msg", Role::Agent, "x");
    m.reference_task_ids = vec!["t1".into()];
    t0.history.push(m);
    let err = e.create_task(t0).await.unwrap_err();
    assert!(matches!(
        err,
        TaskEngineError::ReferenceDepthExceeded { .. }
    ));
}

#[tokio::test]
async fn reference_graph_too_large_rejected() {
    let e = engine();
    let leaf_count = MAX_REFERENCE_GRAPH_NODES + 8;
    for i in 0..leaf_count {
        e.create_task(sample_task(&format!("leaf-{i}")))
            .await
            .unwrap();
    }
    // Root whose history references every leaf, chunked into
    // messages of <= MAX_REFERENCE_TASK_IDS refs each.
    let mut root = sample_task("root");
    let mut leaves: Vec<String> = (0..leaf_count).map(|i| format!("leaf-{i}")).collect();
    let mut idx = 0;
    while !leaves.is_empty() {
        let take = leaves.len().min(acteon_core::MAX_REFERENCE_TASK_IDS);
        let chunk: Vec<String> = leaves.drain(..take).collect();
        let mut m = TaskMessage::text(format!("m{idx}"), Role::Agent, "x");
        m.reference_task_ids = chunk;
        root.history.push(m);
        idx += 1;
    }
    let err = e.create_task(root).await.unwrap_err();
    assert!(matches!(
        err,
        TaskEngineError::ReferenceGraphTooLarge { .. }
    ));
}

#[tokio::test]
async fn failed_graph_check_does_not_consume_dedup_marker() {
    // A graph-check rejection on append must happen *before* the
    // dedup marker is written — otherwise a corrected re-submission
    // with the same messageId would be silently swallowed.
    let e = engine();
    create_with_ref(&e, "x", None).await;
    create_with_ref(&e, "y", Some("x")).await;
    // First attempt: append x -> y closes the cycle x -> y -> x.
    let mut bad = TaskMessage::text("dup-id", Role::Agent, "bad");
    bad.reference_task_ids = vec!["y".into()];
    assert!(e.append_history(&scope(), "x", bad).await.is_err());
    // Re-submit the same messageId without the cycle — must apply.
    let good = TaskMessage::text("dup-id", Role::Agent, "fixed");
    let updated = e.append_history(&scope(), "x", good).await.unwrap();
    assert_eq!(updated.history.len(), 1);
}

#[tokio::test]
async fn reference_walk_follows_edges_across_history_messages() {
    // A task's out-edges are the union over *all* its history
    // messages, not just the first. Build `b` so its only edge to
    // `a` lives in its second message; closing a -> b must still
    // detect the a -> b -> a cycle, which only happens if the
    // walker scans every message of a fetched task.
    let e = engine();
    create_with_ref(&e, "a", None).await;
    let mut b = sample_task("b");
    b.history
        .push(TaskMessage::text("b-m1", Role::Agent, "filler"));
    let mut m2 = TaskMessage::text("b-m2", Role::Agent, "edge");
    m2.reference_task_ids = vec!["a".into()];
    b.history.push(m2);
    e.create_task(b).await.unwrap();
    // Close the cycle: a -> b.
    let mut m = TaskMessage::text("a-edge", Role::Agent, "x");
    m.reference_task_ids = vec!["b".into()];
    let err = e.append_history(&scope(), "a", m).await.unwrap_err();
    assert!(matches!(err, TaskEngineError::ReferenceCycle { .. }));
}

#[tokio::test]
async fn duplicate_message_skips_reference_graph_walk() {
    // Once a messageId is applied, a re-submission is resolved by
    // the read-only dedup probe *before* the reference-graph walk
    // runs. Prove the ordering: re-submit the same id carrying a
    // payload that would fail the walk — the probe short-circuits,
    // so it still succeeds rather than reporting a cycle.
    let e = engine();
    create_with_ref(&e, "p", None).await;
    create_with_ref(&e, "q", Some("p")).await; // q -> p
    // Apply a clean (reference-free) message to p.
    e.append_history(
        &scope(),
        "p",
        TaskMessage::text("same-id", Role::Agent, "clean"),
    )
    .await
    .unwrap();
    // Re-submit the same id, now carrying a cycle-closing p -> q.
    // If the walk ran, this would be a ReferenceCycle; the probe
    // makes it a no-op dedup hit instead.
    let mut replay = TaskMessage::text("same-id", Role::Agent, "would-cycle");
    replay.reference_task_ids = vec!["q".into()];
    let task = e.append_history(&scope(), "p", replay).await.unwrap();
    assert_eq!(task.history.len(), 1);
}

#[tokio::test]
async fn wide_but_bounded_reference_graph_ok() {
    // A fan-out exactly at the node budget must pass — exercises
    // the bounded-concurrency level fetch across several batches
    // and the inclusive `> MAX_REFERENCE_GRAPH_NODES` boundary.
    let e = engine();
    let width = MAX_REFERENCE_GRAPH_NODES;
    for i in 0..width {
        e.create_task(sample_task(&format!("w{i}"))).await.unwrap();
    }
    let mut root = sample_task("wide-root");
    let mut leaves: Vec<String> = (0..width).map(|i| format!("w{i}")).collect();
    let mut idx = 0;
    while !leaves.is_empty() {
        let take = leaves.len().min(acteon_core::MAX_REFERENCE_TASK_IDS);
        let chunk: Vec<String> = leaves.drain(..take).collect();
        let mut m = TaskMessage::text(format!("wm{idx}"), Role::Agent, "x");
        m.reference_task_ids = chunk;
        root.history.push(m);
        idx += 1;
    }
    e.create_task(root).await.unwrap();
    assert!(e.get_task(&scope(), "wide-root").await.unwrap().is_some());
}

// --- Stale-task reaper (fail_if_stale) ---

/// A task whose last progress is `age_secs` in the past with a
/// `ttl_ms` working TTL — stale once `age > ttl`.
fn aged_task(id: &str, age_secs: i64, ttl_ms: i64) -> Task {
    let mut t = sample_task(id);
    t.last_progress_at = Some(Utc::now() - chrono::Duration::seconds(age_secs));
    t.working_ttl_ms = ttl_ms;
    t
}

#[tokio::test]
async fn fail_if_stale_reaps_a_stale_task() {
    let e = engine();
    // Submitted, last progress an hour ago, 60s TTL → stale.
    e.create_task(aged_task("zombie", 3600, 60_000))
        .await
        .unwrap();
    let reaped = e
        .fail_if_stale(&scope(), "zombie", Utc::now())
        .await
        .unwrap();
    assert!(reaped.is_some());
    let t = e.get_task(&scope(), "zombie").await.unwrap().unwrap();
    assert_eq!(t.status.state, TaskState::Failed);
    // The failure carries an explanatory status message.
    assert!(t.status.message.is_some());
}

#[tokio::test]
async fn fail_if_stale_leaves_a_fresh_task() {
    let e = engine();
    // Fresh task: last progress is now, well within its TTL.
    e.create_task(sample_task("alive")).await.unwrap();
    let reaped = e
        .fail_if_stale(&scope(), "alive", Utc::now())
        .await
        .unwrap();
    assert!(reaped.is_none());
    let t = e.get_task(&scope(), "alive").await.unwrap().unwrap();
    assert_eq!(t.status.state, TaskState::Submitted);
}

#[tokio::test]
async fn fail_if_stale_leaves_a_terminal_task() {
    // A terminal task is never stale; fail_if_stale must no-op
    // rather than re-transition it.
    let e = engine();
    e.create_task(sample_task("done")).await.unwrap();
    e.transition_task(&scope(), "done", TaskState::Working, None)
        .await
        .unwrap();
    e.transition_task(&scope(), "done", TaskState::Completed, None)
        .await
        .unwrap();
    let reaped = e.fail_if_stale(&scope(), "done", Utc::now()).await.unwrap();
    assert!(reaped.is_none());
    let t = e.get_task(&scope(), "done").await.unwrap().unwrap();
    assert_eq!(t.status.state, TaskState::Completed);
}

/// Phase 5 adversarial: two reapers racing on the same stale
/// task. Only one transition to Failed should land; the second
/// caller must observe the row is no longer stale (because
/// Failed is terminal) and return None, not double-fail.
#[tokio::test]
async fn fail_if_stale_idempotent_under_concurrent_reapers() {
    let e = Arc::new(engine());
    e.create_task(sample_task("zombie")).await.unwrap();
    e.transition_task(&scope(), "zombie", TaskState::Working, None)
        .await
        .unwrap();
    let future = Utc::now() + chrono::Duration::hours(1);
    // Two reaper attempts run in parallel against the same
    // task. The shared MemoryStateStore enforces CAS, so one
    // wins, the other re-reads and sees a terminal task — must
    // not error.
    let e1 = Arc::clone(&e);
    let e2 = Arc::clone(&e);
    let (r1, r2) = tokio::join!(
        async move { e1.fail_if_stale(&scope(), "zombie", future).await },
        async move { e2.fail_if_stale(&scope(), "zombie", future).await },
    );
    let r1 = r1.unwrap();
    let r2 = r2.unwrap();
    // Exactly one must return Some(reaped); the other Some-or-None
    // depending on race ordering, but a `Some` from the second
    // observer is *also* fine — it just means it read after the
    // first CAS commit but evaluated staleness on a still-stale
    // tick. The invariant the caller cares about is "the task
    // ends up Failed, and the second call did not blow up."
    let final_state = e
        .get_task(&scope(), "zombie")
        .await
        .unwrap()
        .unwrap()
        .status
        .state;
    assert_eq!(final_state, TaskState::Failed);
    // At least one observer must have reaped — sanity check that
    // the reaper did *something*.
    assert!(
        r1.is_some() || r2.is_some(),
        "at least one reaper attempt must have transitioned the task"
    );
}

#[tokio::test]
async fn fail_if_stale_reaps_a_stale_working_task() {
    // Staleness applies to any non-terminal state. Reap a Working
    // task by evaluating against a `now` far past its TTL.
    let e = engine();
    e.create_task(sample_task("busy")).await.unwrap();
    e.transition_task(&scope(), "busy", TaskState::Working, None)
        .await
        .unwrap();
    let far_future = Utc::now() + chrono::Duration::days(1);
    let reaped = e.fail_if_stale(&scope(), "busy", far_future).await.unwrap();
    assert!(reaped.is_some());
    let t = e.get_task(&scope(), "busy").await.unwrap().unwrap();
    assert_eq!(t.status.state, TaskState::Failed);
}

#[tokio::test]
async fn fail_if_stale_on_missing_task_is_noop() {
    let e = engine();
    let reaped = e
        .fail_if_stale(&scope(), "ghost", Utc::now())
        .await
        .unwrap();
    assert!(reaped.is_none());
}

// --- Audit integration ---

use acteon_audit::store::AuditStore;
use acteon_audit::{AuditError, AuditPage, AuditQuery, AuditRecord};

/// In-memory `AuditStore` that just collects every record it is
/// handed, so a test can assert on what the engine emitted.
#[derive(Default)]
struct CollectingAudit {
    records: parking_lot::Mutex<Vec<AuditRecord>>,
}

impl CollectingAudit {
    fn records(&self) -> Vec<AuditRecord> {
        self.records.lock().clone()
    }
}

#[async_trait::async_trait]
impl AuditStore for CollectingAudit {
    async fn record(&self, entry: AuditRecord) -> Result<(), AuditError> {
        self.records.lock().push(entry);
        Ok(())
    }
    async fn get_by_action_id(&self, _: &str) -> Result<Option<AuditRecord>, AuditError> {
        Ok(None)
    }
    async fn get_by_id(&self, _: &str) -> Result<Option<AuditRecord>, AuditError> {
        Ok(None)
    }
    async fn query(&self, _: &AuditQuery) -> Result<AuditPage, AuditError> {
        Ok(AuditPage {
            records: Vec::new(),
            total: Some(0),
            limit: 0,
            offset: 0,
            next_cursor: None,
        })
    }
    async fn cleanup_expired(&self) -> Result<u64, AuditError> {
        Ok(0)
    }
}

/// An audit backend that can be unavailable for a committed task
/// transition, then restored for recovery.
struct ToggleAudit {
    unavailable: AtomicBool,
    records: Mutex<HashMap<String, AuditRecord>>,
}

impl ToggleAudit {
    fn new() -> Self {
        Self {
            unavailable: AtomicBool::new(false),
            records: Mutex::new(HashMap::new()),
        }
    }

    fn set_unavailable(&self, unavailable: bool) {
        self.unavailable.store(unavailable, Ordering::SeqCst);
    }
}

#[async_trait::async_trait]
impl AuditStore for ToggleAudit {
    async fn record(&self, entry: AuditRecord) -> Result<(), AuditError> {
        if self.unavailable.load(Ordering::SeqCst) {
            return Err(AuditError::Storage("synthetic audit outage".into()));
        }
        self.records.lock().unwrap().insert(entry.id.clone(), entry);
        Ok(())
    }

    async fn get_by_action_id(&self, action_id: &str) -> Result<Option<AuditRecord>, AuditError> {
        if self.unavailable.load(Ordering::SeqCst) {
            return Err(AuditError::Storage("synthetic audit outage".into()));
        }
        Ok(self
            .records
            .lock()
            .unwrap()
            .values()
            .find(|record| record.action_id == action_id)
            .cloned())
    }

    async fn get_by_id(&self, id: &str) -> Result<Option<AuditRecord>, AuditError> {
        if self.unavailable.load(Ordering::SeqCst) {
            return Err(AuditError::Storage("synthetic audit outage".into()));
        }
        Ok(self.records.lock().unwrap().get(id).cloned())
    }

    async fn query(&self, _: &AuditQuery) -> Result<AuditPage, AuditError> {
        Ok(AuditPage {
            records: Vec::new(),
            total: Some(0),
            limit: 0,
            offset: 0,
            next_cursor: None,
        })
    }

    async fn cleanup_expired(&self) -> Result<u64, AuditError> {
        Ok(0)
    }
}

/// An audit store that always fails to record — proves an audit
/// write failure never fails the underlying mutation.
struct FailingAudit;

#[async_trait::async_trait]
impl AuditStore for FailingAudit {
    async fn record(&self, _: AuditRecord) -> Result<(), AuditError> {
        Err(AuditError::Storage("synthetic audit failure".into()))
    }
    async fn get_by_action_id(&self, _: &str) -> Result<Option<AuditRecord>, AuditError> {
        Ok(None)
    }
    async fn get_by_id(&self, _: &str) -> Result<Option<AuditRecord>, AuditError> {
        Ok(None)
    }
    async fn query(&self, _: &AuditQuery) -> Result<AuditPage, AuditError> {
        Ok(AuditPage {
            records: Vec::new(),
            total: Some(0),
            limit: 0,
            offset: 0,
            next_cursor: None,
        })
    }
    async fn cleanup_expired(&self) -> Result<u64, AuditError> {
        Ok(0)
    }
}

fn audited_engine() -> (TaskEngine, Arc<CollectingAudit>) {
    let audit = Arc::new(CollectingAudit::default());
    let engine = TaskEngine::new(Arc::new(MemoryStateStore::new()))
        .with_audit(Arc::clone(&audit) as Arc<dyn AuditStore>);
    (engine, audit)
}

#[tokio::test]
async fn audit_records_task_creation() {
    let (e, audit) = audited_engine();
    e.create_task(sample_task("t1")).await.unwrap();
    let records = audit.records();
    assert_eq!(records.len(), 1);
    let r = &records[0];
    assert_eq!(r.action_id, "t1");
    assert_eq!(r.provider, "a2a");
    assert_eq!(r.action_type, "a2a.task.transition");
    assert_eq!(r.outcome, "submitted");
    assert_eq!(r.outcome_details["operation"], "create");
    // A fresh task has no prior state.
    assert!(r.outcome_details["from_state"].is_null());
    assert_eq!(r.outcome_details["to_state"], "submitted");
}

#[tokio::test]
async fn push_config_audit_records_are_sanitized() {
    let (e, audit) = audited_engine();
    let task = sample_task("t1");
    e.create_task(task.clone()).await.unwrap();
    let mut config = test_push_config(&task, "callback-1");
    config.url = "https://hooks.example/a2a?secret=url-secret".into();
    config.token = Some("bearer-secret".into());
    config.authentication = Some(acteon_core::PushAuthentication {
        schemes: vec!["Bearer".into()],
        credentials: Some("credential-secret".into()),
        credentials_ref: None,
    });
    e.upsert_push_config(&scope(), "t1", config).await.unwrap();
    e.delete_push_config(&scope(), "t1", "callback-1")
        .await
        .unwrap();

    let records: Vec<_> = audit
        .records()
        .into_iter()
        .filter(|record| record.action_type == "a2a.task.push_config")
        .collect();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].outcome_details["operation"], "create");
    assert_eq!(records[1].outcome_details["operation"], "delete");
    for record in records {
        assert_eq!(record.action_id, "t1");
        assert_eq!(record.outcome_details["config_id"], "callback-1");
        let encoded = serde_json::to_string(&record).unwrap();
        for secret in ["url-secret", "bearer-secret", "credential-secret"] {
            assert!(!encoded.contains(secret), "audit leaked {secret}");
        }
    }
}

#[tokio::test]
async fn audit_records_state_transition_with_from_state() {
    let (e, audit) = audited_engine();
    e.create_task(sample_task("t1")).await.unwrap();
    e.transition_task(&scope(), "t1", TaskState::Working, None)
        .await
        .unwrap();
    let records = audit.records();
    assert_eq!(records.len(), 2);
    let t = &records[1];
    assert_eq!(t.outcome_details["operation"], "transition");
    assert_eq!(t.outcome_details["from_state"], "submitted");
    assert_eq!(t.outcome_details["to_state"], "working");
    assert_eq!(t.outcome, "working");

    let terminal = e
        .transition_task(&scope(), "t1", TaskState::Canceled, None)
        .await
        .unwrap();
    let records = audit.records();
    assert_eq!(records.len(), 3);
    let receipt = &records[2];
    assert_eq!(receipt.id, task_terminal_audit_id(&terminal));
    assert_eq!(receipt.outcome_details["from_state"], "working");
    assert_eq!(receipt.outcome_details["to_state"], "canceled");
    assert_eq!(receipt.outcome, "canceled");
}

#[tokio::test]
async fn audit_records_history_and_artifact_operations() {
    let (e, audit) = audited_engine();
    e.create_task(sample_task("t1")).await.unwrap();
    e.append_history(&scope(), "t1", TaskMessage::text("m1", Role::User, "hi"))
        .await
        .unwrap();
    e.apply_artifact_update(
        &scope(),
        TaskArtifactUpdateEvent::single_shot("t1", Artifact::new("art-1", vec![Part::text("out")])),
    )
    .await
    .unwrap();
    let ops: Vec<String> = audit
        .records()
        .iter()
        .map(|r| r.outcome_details["operation"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ops, vec!["create", "append_history", "artifact_update"]);
}

#[tokio::test]
async fn audit_records_stale_task_reap() {
    let (e, audit) = audited_engine();
    e.create_task(aged_task("zombie", 3600, 60_000))
        .await
        .unwrap();
    e.fail_if_stale(&scope(), "zombie", Utc::now())
        .await
        .unwrap()
        .expect("task should be reaped");
    let records = audit.records();
    // create + reap.
    assert_eq!(records.len(), 2);
    let reap = &records[1];
    assert_eq!(reap.outcome_details["operation"], "reap");
    assert_eq!(reap.outcome_details["from_state"], "submitted");
    assert_eq!(reap.outcome, "failed");
}

#[tokio::test]
async fn audit_skips_rejected_transition() {
    // An illegal transition errors before the CAS commit, so no
    // audit record is emitted for it.
    let (e, audit) = audited_engine();
    e.create_task(sample_task("t1")).await.unwrap();
    // Submitted -> Completed is illegal.
    e.transition_task(&scope(), "t1", TaskState::Completed, None)
        .await
        .unwrap_err();
    // Only the creation record exists.
    assert_eq!(audit.records().len(), 1);
}

#[tokio::test]
async fn audit_failure_does_not_fail_mutation() {
    // An audit write failure is logged, never propagated — the
    // task transition still succeeds and persists.
    let engine = TaskEngine::new(Arc::new(MemoryStateStore::new()))
        .with_audit(Arc::new(FailingAudit) as Arc<dyn AuditStore>);
    engine.create_task(sample_task("t1")).await.unwrap();
    let updated = engine
        .transition_task(&scope(), "t1", TaskState::Working, None)
        .await
        .unwrap();
    assert_eq!(updated.status.state, TaskState::Working);
}

#[tokio::test]
async fn terminal_task_audit_replays_after_outage_with_one_stable_receipt() {
    let state = Arc::new(MemoryStateStore::new());
    let audit = Arc::new(ToggleAudit::new());
    let engine =
        TaskEngine::new(state.clone()).with_audit(Arc::clone(&audit) as Arc<dyn AuditStore>);
    engine.create_task(sample_task("t1")).await.unwrap();
    engine
        .transition_task(&scope(), "t1", TaskState::Working, None)
        .await
        .unwrap();

    audit.set_unavailable(true);
    let terminal = engine
        .transition_task(&scope(), "t1", TaskState::Canceled, None)
        .await
        .unwrap();
    assert_eq!(terminal.status.state, TaskState::Canceled);
    let receipt_id = task_terminal_audit_id(&terminal);

    audit.set_unavailable(false);
    let recovered = TaskEngine::new(state)
        .with_audit(Arc::clone(&audit) as Arc<dyn AuditStore>)
        .reconcile_terminal_audits()
        .await
        .unwrap();
    assert_eq!(recovered, 1);
    let record = audit
        .get_by_id(&receipt_id)
        .await
        .unwrap()
        .expect("recovery writes the terminal task receipt");
    assert_eq!(record.outcome, "canceled");
    assert_eq!(record.outcome_details["operation"], "terminal_recovery");
    assert_eq!(engine.reconcile_terminal_audits().await.unwrap(), 0);
}

#[tokio::test]
async fn engine_without_audit_emits_nothing() {
    // The bare engine (no audit sink) still mutates correctly.
    let e = engine();
    e.create_task(sample_task("t1")).await.unwrap();
    e.transition_task(&scope(), "t1", TaskState::Working, None)
        .await
        .unwrap();
    assert!(e.audit.is_none());
}

// --- Human-in-the-loop pauses (BusApproval generalization) ---

use acteon_core::BusApprovalStatus;

/// Read the persisted approval row for an id straight from the
/// engine's state store.
async fn stored_approval(e: &TaskEngine, approval_id: &str) -> Option<BusApproval> {
    let key = StateKey::new("agents", "demo", KeyKind::BusApproval, approval_id);
    let raw = e.state.get(&key).await.unwrap()?;
    Some(serde_json::from_str(&raw).unwrap())
}

/// Count the persisted `BusApproval` rows in the test scope.
async fn approval_row_count(e: &TaskEngine) -> usize {
    e.state
        .scan_keys("agents", "demo", KeyKind::BusApproval, None)
        .await
        .unwrap()
        .len()
}

/// Move a freshly-created task to `Working` — the only state A2A
/// allows `InputRequired` / `AuthRequired` to be entered from.
async fn working_task(e: &TaskEngine, id: &str) {
    e.create_task(sample_task(id)).await.unwrap();
    e.transition_task(&scope(), id, TaskState::Working, None)
        .await
        .unwrap();
}

fn authorization_requirement() -> TaskAuthorizationRequirement {
    TaskAuthorizationRequirement {
        verifier_id: "test-verifier".into(),
        verifier_revision: 1,
        authorization_request_id: "request-1".into(),
        recipient: acteon_core::PrincipalIdentity::new(
            "test-agent",
            acteon_core::PrincipalKind::Agent,
        )
        .unwrap(),
        credential_authority: "test-authority".into(),
        audience: "test-audience".into(),
        required_scopes: vec!["read".into()],
    }
}

#[tokio::test]
async fn pause_for_human_input_required() {
    let e = engine();
    working_task(&e, "t1").await;
    let (task, approval) = e
        .pause_for_human(
            &scope(),
            "t1",
            PauseKind::UserInput,
            Some("clarify the date".into()),
            None,
        )
        .await
        .unwrap();
    assert_eq!(task.status.state, TaskState::InputRequired);
    assert_eq!(
        task.pending_approval_id.as_deref(),
        Some(approval.approval_id.as_str()),
    );
    assert_eq!(approval.kind, PauseKind::UserInput);
    assert_eq!(approval.task_id.as_deref(), Some("t1"));
    assert_eq!(approval.status, BusApprovalStatus::Pending);
    assert!(approval.envelope.is_none());
    assert!(approval.conversation_id.is_none());
    let prompt = task.status.message.as_ref().unwrap();
    assert_eq!(prompt.role, TaskRole::Agent);
    assert_eq!(prompt.task_id.as_deref(), Some("t1"));
    assert_eq!(prompt.parts[0].text.as_deref(), Some("clarify the date"));
    // The row is persisted, not just returned, and is well-formed.
    let stored = stored_approval(&e, &approval.approval_id).await.unwrap();
    assert_eq!(stored.kind, PauseKind::UserInput);
    stored.validate().unwrap();
}

#[tokio::test]
async fn pause_for_authorization_auth_required() {
    let e = engine();
    working_task(&e, "t1").await;
    let (task, approval) = e
        .pause_for_authorization(&scope(), "t1", authorization_requirement(), None, None)
        .await
        .unwrap();
    assert_eq!(task.status.state, TaskState::AuthRequired);
    assert_eq!(approval.kind, PauseKind::UserAuth);
    assert_eq!(approval.task_id.as_deref(), Some("t1"));
    assert_eq!(
        approval
            .authorization_requirement
            .as_ref()
            .unwrap()
            .verifier_id,
        "test-verifier"
    );
}

#[tokio::test]
async fn pause_for_human_refuses_unbound_auth() {
    let e = engine();
    working_task(&e, "t1").await;
    assert_eq!(
        e.pause_for_human(&scope(), "t1", PauseKind::UserAuth, None, None)
            .await
            .unwrap_err(),
        TaskEngineError::AuthorizationRequirementRequired
    );
    assert_eq!(approval_row_count(&e).await, 0);
    assert_eq!(
        e.get_task(&scope(), "t1")
            .await
            .unwrap()
            .unwrap()
            .status
            .state,
        TaskState::Working
    );
}

#[tokio::test]
async fn pause_for_human_writes_pending_index() {
    let e = engine();
    working_task(&e, "t1").await;
    let (_, approval) = e
        .pause_for_human(&scope(), "t1", PauseKind::UserInput, None, None)
        .await
        .unwrap();
    let idx = StateKey::new(
        "agents",
        "demo",
        KeyKind::PendingBusApprovals,
        &approval.approval_id,
    );
    assert!(e.state.get(&idx).await.unwrap().is_some());
}

#[tokio::test]
async fn pause_for_human_recovers_a_lost_task_cas_acknowledgement() {
    let faults = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
    let e = TaskEngine::new(faults.clone());
    working_task(&e, "t1").await;
    faults
        .fail_next(
            KeyKind::A2aTask,
            WriteOperation::CompareAndSwap,
            FaultTiming::After,
        )
        .unwrap();

    let (task, approval) = e
        .pause_for_human(&scope(), "t1", PauseKind::UserInput, None, None)
        .await
        .unwrap();
    assert_eq!(task.status.state, TaskState::InputRequired);
    assert_eq!(
        task.pending_approval_id.as_deref(),
        Some(approval.approval_id.as_str())
    );
    assert_eq!(
        stored_approval(&e, &approval.approval_id)
            .await
            .unwrap()
            .status,
        BusApprovalStatus::Pending
    );
}

#[tokio::test]
async fn pause_for_human_rejects_operator_kind() {
    let e = engine();
    working_task(&e, "t1").await;
    let err = e
        .pause_for_human(&scope(), "t1", PauseKind::OperatorApproval, None, None)
        .await
        .unwrap_err();
    assert!(matches!(err, TaskEngineError::InvalidPauseKind(_)));
    // Rejected before any write: the task is untouched and no
    // approval row exists.
    let t = e.get_task(&scope(), "t1").await.unwrap().unwrap();
    assert_eq!(t.status.state, TaskState::Working);
    assert!(t.pending_approval_id.is_none());
    assert_eq!(approval_row_count(&e).await, 0);
}

#[tokio::test]
async fn pause_for_human_missing_task_leaves_no_orphan() {
    let e = engine();
    let err = e
        .pause_for_human(&scope(), "ghost", PauseKind::UserInput, None, None)
        .await
        .unwrap_err();
    assert!(matches!(err, TaskEngineError::NotFound(_)));
    // The approval row written before the failed task mutation
    // was cleaned up.
    assert_eq!(approval_row_count(&e).await, 0);
}

#[tokio::test]
async fn pause_for_human_illegal_transition_leaves_no_orphan() {
    // `Submitted` cannot go straight to `InputRequired`; the pause
    // must fail and clean up the approval row it pre-wrote.
    let e = engine();
    e.create_task(sample_task("t1")).await.unwrap();
    let err = e
        .pause_for_human(&scope(), "t1", PauseKind::UserInput, None, None)
        .await
        .unwrap_err();
    assert!(matches!(err, TaskEngineError::Validation(_)));
    let t = e.get_task(&scope(), "t1").await.unwrap().unwrap();
    assert_eq!(t.status.state, TaskState::Submitted);
    assert!(t.pending_approval_id.is_none());
    assert_eq!(approval_row_count(&e).await, 0);
}

#[tokio::test]
async fn pause_for_human_via_scoped_engine() {
    let e = engine();
    working_task(&e, "t1").await;
    let scoped = ScopedTaskEngine::new(e, scope());
    let (task, approval) = scoped
        .pause_for_authorization("t1", authorization_requirement(), None, None)
        .await
        .unwrap();
    assert_eq!(task.status.state, TaskState::AuthRequired);
    assert_eq!(approval.kind, PauseKind::UserAuth);
}

fn input_response(task_id: &str, message_id: &str, text: &str) -> TaskMessage {
    let mut message = TaskMessage::text(message_id, TaskRole::User, text);
    message.task_id = Some(task_id.to_string());
    message
}

#[tokio::test]
async fn resolve_input_resumes_task_and_closes_approval() {
    let e = engine();
    working_task(&e, "t1").await;
    let current = e.get_task(&scope(), "t1").await.unwrap().unwrap();
    e.upsert_push_config(&scope(), "t1", test_push_config(&current, "callback"))
        .await
        .unwrap();
    let (_, challenge) = e
        .pause_for_human(&scope(), "t1", PauseKind::UserInput, None, None)
        .await
        .unwrap();
    let ready_key = scope().push_ready_key("t1");
    e.state.delete(&ready_key).await.unwrap();
    let (task, approval) = e
        .resolve_input(
            &scope(),
            "t1",
            &challenge.approval_id,
            input_response("t1", "response-1", "2027-01-04"),
            "alice",
        )
        .await
        .unwrap();

    assert_eq!(task.status.state, TaskState::Working);
    assert!(task.pending_approval_id.is_none());
    assert_eq!(task.history.last().unwrap().message_id, "response-1");
    assert_eq!(approval.status, BusApprovalStatus::Approved);
    assert_eq!(approval.decided_by.as_deref(), Some("alice"));
    assert_eq!(
        approval.task_resolution.as_ref().unwrap().message_id,
        "response-1"
    );
    assert!(e.state.get(&ready_key).await.unwrap().is_some());
    let idx = StateKey::new(
        "agents",
        "demo",
        KeyKind::PendingBusApprovals,
        &challenge.approval_id,
    );
    assert!(e.state.get(&idx).await.unwrap().is_none());
}

#[tokio::test]
async fn resolve_input_retry_is_idempotent() {
    let e = engine();
    working_task(&e, "t1").await;
    let (_, challenge) = e
        .pause_for_human(&scope(), "t1", PauseKind::UserInput, None, None)
        .await
        .unwrap();
    let response = input_response("t1", "response-1", "same answer");
    e.resolve_input(
        &scope(),
        "t1",
        &challenge.approval_id,
        response.clone(),
        "alice",
    )
    .await
    .unwrap();
    let (task, approval) = e
        .resolve_input(&scope(), "t1", &challenge.approval_id, response, "alice")
        .await
        .unwrap();
    assert_eq!(
        task.history
            .iter()
            .filter(|message| message.message_id == "response-1")
            .count(),
        1
    );
    assert_eq!(approval.status, BusApprovalStatus::Approved);
}

#[tokio::test]
async fn resolve_input_recovers_after_task_commit_before_approval_finalize() {
    let e = engine();
    working_task(&e, "t1").await;
    let (_, challenge) = e
        .pause_for_human(&scope(), "t1", PauseKind::UserInput, None, None)
        .await
        .unwrap();
    let response = input_response("t1", "response-1", "recover me");
    let resolution = TaskPauseResolution {
        message_id: response.message_id.clone(),
        content_digest: task_message_digest(&response).unwrap(),
    };
    e.claim_input_resolution(&scope(), "t1", &challenge.approval_id, &resolution, "alice")
        .await
        .unwrap();
    e.apply_input_resolution(
        &scope(),
        "t1",
        &challenge.approval_id,
        &resolution,
        response.clone(),
    )
    .await
    .unwrap();
    assert_eq!(
        stored_approval(&e, &challenge.approval_id)
            .await
            .unwrap()
            .status,
        BusApprovalStatus::Approving
    );

    let (task, approval) = e
        .resolve_input(&scope(), "t1", &challenge.approval_id, response, "alice")
        .await
        .unwrap();
    assert_eq!(task.status.state, TaskState::Working);
    assert_eq!(approval.status, BusApprovalStatus::Approved);
}

#[tokio::test]
async fn resolve_input_closes_claim_if_task_is_canceled_before_commit() {
    let e = engine();
    working_task(&e, "t1").await;
    let (_, challenge) = e
        .pause_for_human(&scope(), "t1", PauseKind::UserInput, None, None)
        .await
        .unwrap();
    let response = input_response("t1", "response-1", "too late");
    let resolution = TaskPauseResolution {
        message_id: response.message_id.clone(),
        content_digest: task_message_digest(&response).unwrap(),
    };
    e.claim_input_resolution(&scope(), "t1", &challenge.approval_id, &resolution, "alice")
        .await
        .unwrap();
    e.transition_task(&scope(), "t1", TaskState::Canceled, None)
        .await
        .unwrap();

    let error = e
        .resolve_input(&scope(), "t1", &challenge.approval_id, response, "alice")
        .await
        .unwrap_err();
    assert!(matches!(error, TaskEngineError::ChallengeMismatch { .. }));
    assert_eq!(
        stored_approval(&e, &challenge.approval_id)
            .await
            .unwrap()
            .status,
        BusApprovalStatus::Rejected
    );
    let index = StateKey::new(
        "agents",
        "demo",
        KeyKind::PendingBusApprovals,
        &challenge.approval_id,
    );
    assert!(e.state.get(&index).await.unwrap().is_none());
}

#[tokio::test]
async fn resolve_input_rejects_conflicting_retry() {
    let e = engine();
    working_task(&e, "t1").await;
    let (_, challenge) = e
        .pause_for_human(&scope(), "t1", PauseKind::UserInput, None, None)
        .await
        .unwrap();
    e.resolve_input(
        &scope(),
        "t1",
        &challenge.approval_id,
        input_response("t1", "response-1", "first"),
        "alice",
    )
    .await
    .unwrap();
    let error = e
        .resolve_input(
            &scope(),
            "t1",
            &challenge.approval_id,
            input_response("t1", "response-1", "changed"),
            "alice",
        )
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        TaskEngineError::ChallengeResponseConflict(_)
    ));
}

#[tokio::test]
async fn resolve_input_refuses_auth_challenge() {
    let e = engine();
    working_task(&e, "t1").await;
    let (_, challenge) = e
        .pause_for_authorization(&scope(), "t1", authorization_requirement(), None, None)
        .await
        .unwrap();
    let error = e
        .resolve_input(
            &scope(),
            "t1",
            &challenge.approval_id,
            input_response("t1", "response-1", "secret"),
            "alice",
        )
        .await
        .unwrap_err();
    assert!(matches!(error, TaskEngineError::ChallengeKind { .. }));
    let task = e.get_task(&scope(), "t1").await.unwrap().unwrap();
    assert_eq!(task.status.state, TaskState::AuthRequired);
    assert_eq!(
        stored_approval(&e, &challenge.approval_id)
            .await
            .unwrap()
            .status,
        BusApprovalStatus::Pending
    );
}

#[tokio::test]
async fn resolve_input_expires_challenge_without_resuming_task() {
    let clock = Arc::new(acteon_time::ManualClock::new(
        DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
    ));
    let e = TaskEngine::new(Arc::new(MemoryStateStore::new())).with_clock(clock.clone());
    working_task(&e, "t1").await;
    let (_, challenge) = e
        .pause_for_human(
            &scope(),
            "t1",
            PauseKind::UserInput,
            None,
            Some(Duration::from_secs(1)),
        )
        .await
        .unwrap();
    clock.advance_to(Duration::from_secs(1)).unwrap();

    let error = e
        .resolve_input(
            &scope(),
            "t1",
            &challenge.approval_id,
            input_response("t1", "response-1", "too late"),
            "alice",
        )
        .await
        .unwrap_err();
    assert!(matches!(error, TaskEngineError::ChallengeExpired(_)));
    let task = e.get_task(&scope(), "t1").await.unwrap().unwrap();
    assert_eq!(task.status.state, TaskState::Failed);
    assert!(task.pending_approval_id.is_none());
    assert_eq!(
        stored_approval(&e, &challenge.approval_id)
            .await
            .unwrap()
            .status,
        BusApprovalStatus::Expired
    );
    let index = StateKey::new(
        "agents",
        "demo",
        KeyKind::PendingBusApprovals,
        &challenge.approval_id,
    );
    assert!(e.state.get(&index).await.unwrap().is_none());
}

// --- SSE event emission (Phase 3.2.a) ---

#[tokio::test]
async fn transition_emits_a_task_transitioned_event_when_sink_attached() {
    let (tx, mut rx) = tokio::sync::broadcast::channel::<acteon_core::StreamEvent>(16);
    let e = TaskEngine::new(Arc::new(MemoryStateStore::new())).with_stream_tx(tx);
    e.create_task(sample_task("t1")).await.unwrap();
    e.transition_task(&scope(), "t1", TaskState::Working, None)
        .await
        .unwrap();
    let evt = tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv())
        .await
        .expect("emission within the timeout")
        .expect("broadcast receive ok");
    assert_eq!(evt.namespace, "agents");
    assert_eq!(evt.tenant, "demo");
    assert_eq!(evt.action_type.as_deref(), Some("a2a.task"));
    assert_eq!(evt.action_id.as_deref(), Some("t1"));
    match evt.event_type {
        acteon_core::StreamEventType::TaskTransitioned { task_id, from, to } => {
            assert_eq!(task_id, "t1");
            assert_eq!(from, TaskState::Submitted);
            assert_eq!(to, TaskState::Working);
        }
        other => panic!("expected TaskTransitioned, got {other:?}"),
    }
}

#[tokio::test]
async fn append_history_emits_a_task_history_appended_event() {
    let (tx, mut rx) = tokio::sync::broadcast::channel::<acteon_core::StreamEvent>(16);
    let e = TaskEngine::new(Arc::new(MemoryStateStore::new())).with_stream_tx(tx);
    e.create_task(sample_task("t1")).await.unwrap();
    // Drain the create-emission (which is none — create does not emit).
    // First emission comes from the append.
    let msg = user_msg_in_task("m-1", "t1");
    e.append_history(&scope(), "t1", msg).await.unwrap();
    let evt = tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv())
        .await
        .expect("emission within timeout")
        .expect("broadcast ok");
    assert_eq!(evt.action_id.as_deref(), Some("t1"));
    match evt.event_type {
        acteon_core::StreamEventType::TaskHistoryAppended {
            task_id,
            message_id,
        } => {
            assert_eq!(task_id, "t1");
            assert_eq!(message_id, "m-1");
        }
        other => panic!("expected TaskHistoryAppended, got {other:?}"),
    }
}

#[tokio::test]
async fn apply_artifact_update_emits_a_task_artifact_updated_event() {
    let (tx, mut rx) = tokio::sync::broadcast::channel::<acteon_core::StreamEvent>(16);
    let e = TaskEngine::new(Arc::new(MemoryStateStore::new())).with_stream_tx(tx);
    e.create_task(sample_task("t1")).await.unwrap();
    let ev =
        TaskArtifactUpdateEvent::single_shot("t1", Artifact::new("art-1", vec![Part::text("ok")]));
    // `single_shot` flips `last_chunk` to true — assert it carries through.
    e.apply_artifact_update(&scope(), ev).await.unwrap();
    let evt = tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv())
        .await
        .expect("emission within timeout")
        .expect("broadcast ok");
    assert_eq!(evt.action_id.as_deref(), Some("t1"));
    match evt.event_type {
        acteon_core::StreamEventType::TaskArtifactUpdated {
            task_id,
            artifact_id,
            last_chunk,
        } => {
            assert_eq!(task_id, "t1");
            assert_eq!(artifact_id, "art-1");
            assert!(last_chunk, "single_shot must propagate last_chunk = true");
        }
        other => panic!("expected TaskArtifactUpdated, got {other:?}"),
    }
}

#[tokio::test]
async fn upsert_artifact_emits_a_task_artifact_updated_event_with_last_chunk_false() {
    let (tx, mut rx) = tokio::sync::broadcast::channel::<acteon_core::StreamEvent>(16);
    let e = TaskEngine::new(Arc::new(MemoryStateStore::new())).with_stream_tx(tx);
    e.create_task(sample_task("t1")).await.unwrap();
    e.upsert_artifact(
        &scope(),
        "t1",
        Artifact::new("art-9", vec![Part::text("direct")]),
        false,
    )
    .await
    .unwrap();
    let evt = tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv())
        .await
        .expect("emission within timeout")
        .expect("broadcast ok");
    match evt.event_type {
        acteon_core::StreamEventType::TaskArtifactUpdated {
            task_id,
            artifact_id,
            last_chunk,
        } => {
            assert_eq!(task_id, "t1");
            assert_eq!(artifact_id, "art-9");
            assert!(!last_chunk, "upsert path defaults last_chunk = false");
        }
        other => panic!("expected TaskArtifactUpdated, got {other:?}"),
    }
}

#[tokio::test]
async fn pause_for_human_emits_a_task_transitioned_event() {
    let (tx, mut rx) = tokio::sync::broadcast::channel::<acteon_core::StreamEvent>(16);
    let e = TaskEngine::new(Arc::new(MemoryStateStore::new())).with_stream_tx(tx);
    e.create_task(sample_task("t1")).await.unwrap();
    // Drain the Submitted → Working emission from the transition.
    e.transition_task(&scope(), "t1", TaskState::Working, None)
        .await
        .unwrap();
    let _ = rx.recv().await.unwrap();
    // Now pause: emits Working → AuthRequired.
    e.pause_for_authorization(&scope(), "t1", authorization_requirement(), None, None)
        .await
        .unwrap();
    let evt = tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv())
        .await
        .expect("emission within timeout")
        .expect("broadcast ok");
    match evt.event_type {
        acteon_core::StreamEventType::TaskTransitioned { from, to, .. } => {
            assert_eq!(from, TaskState::Working);
            assert_eq!(to, TaskState::AuthRequired);
        }
        other => panic!("expected TaskTransitioned, got {other:?}"),
    }
}

#[tokio::test]
async fn fail_if_stale_emits_a_task_transitioned_to_failed_event() {
    let (tx, mut rx) = tokio::sync::broadcast::channel::<acteon_core::StreamEvent>(16);
    let e = TaskEngine::new(Arc::new(MemoryStateStore::new())).with_stream_tx(tx);
    e.create_task(sample_task("t1")).await.unwrap();
    e.transition_task(&scope(), "t1", TaskState::Working, None)
        .await
        .unwrap();
    // Drain the two earlier emissions (create has none; transition has one).
    let _ = rx.recv().await.unwrap();
    // Default `working_ttl_ms` is 30 minutes; jump an hour ahead to
    // make the task indisputably stale to the reaper.
    let future = Utc::now() + chrono::Duration::hours(1);
    let reaped = e
        .fail_if_stale(&scope(), "t1", future)
        .await
        .unwrap()
        .expect("task should be reaped");
    assert_eq!(reaped.status.state, TaskState::Failed);
    let evt = tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv())
        .await
        .expect("emission within timeout")
        .expect("broadcast ok");
    match evt.event_type {
        acteon_core::StreamEventType::TaskTransitioned { from, to, .. } => {
            assert_eq!(from, TaskState::Working);
            assert_eq!(to, TaskState::Failed);
        }
        other => panic!("expected TaskTransitioned, got {other:?}"),
    }
}

/// Build a user message scoped to a parent task — needed because
/// `append_history` runs `validate_in_task` against the parent id.
fn user_msg_in_task(message_id: &str, task_id: &str) -> TaskMessage {
    let mut m = TaskMessage::text(message_id.to_string(), acteon_core::TaskRole::User, "hi");
    m.task_id = Some(task_id.to_string());
    m
}

#[tokio::test]
async fn transition_without_sink_is_a_noop() {
    // Without a stream sink, the engine still functions and
    // doesn't pay for the pre-mutation read.
    let e = engine();
    e.create_task(sample_task("t1")).await.unwrap();
    e.transition_task(&scope(), "t1", TaskState::Working, None)
        .await
        .unwrap();
    // Nothing observable to assert beyond "didn't error".
}

#[tokio::test]
async fn transition_no_emission_on_illegal_transition() {
    let (tx, mut rx) = tokio::sync::broadcast::channel::<acteon_core::StreamEvent>(16);
    let e = TaskEngine::new(Arc::new(MemoryStateStore::new())).with_stream_tx(tx);
    e.create_task(sample_task("t1")).await.unwrap();
    // Submitted → InputRequired is illegal (only Working allows it).
    let err = e
        .transition_task(&scope(), "t1", TaskState::InputRequired, None)
        .await
        .unwrap_err();
    assert!(matches!(err, TaskEngineError::Validation(_)));
    // No event emitted for a failed transition.
    let recv = tokio::time::timeout(std::time::Duration::from_millis(50), rx.recv()).await;
    assert!(
        recv.is_err(),
        "no event should be emitted on failed transition"
    );
}
#[tokio::test]
async fn legacy_task_access_uses_durable_acceptance_even_without_display_metadata() {
    let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let trusted = TaskEngine::new(state.clone());
    let task = Task::new("governed", "prod", "acme");
    assert!(task.metadata.is_empty());
    trusted.create_task(task).await.unwrap();
    let journal = StateKey::new(
        "prod",
        "acme",
        KeyKind::Custom(crate::agent_runtime::ACCEPTANCE_KIND.into()),
        "governed",
    );
    state
        .set(&journal, "retained acceptance", None)
        .await
        .unwrap();
    let legacy = TaskEngine::new(state.clone()).with_legacy_task_access();
    let scope = TaskScope::new("prod", "acme");
    assert!(legacy.get_task(&scope, "governed").await.unwrap().is_none());
    assert!(legacy.list_tasks(&scope).await.unwrap().is_empty());
    assert!(matches!(
        legacy
            .append_history(
                &scope,
                "governed",
                TaskMessage::text("message", TaskRole::User, "injected")
            )
            .await,
        Err(TaskEngineError::NotFound(_))
    ));
    assert!(matches!(
        legacy
            .transition_task(&scope, "governed", TaskState::Canceled, None)
            .await,
        Err(TaskEngineError::NotFound(_))
    ));
    let retained = trusted.get_task(&scope, "governed").await.unwrap().unwrap();
    assert_eq!(retained.status.state, TaskState::Submitted);
    assert!(retained.history.is_empty());
    // A damaged display ID cannot escape the scan's actual storage key.
    let mut damaged = retained;
    damaged.id = "display-decoy".into();
    state
        .set(
            &scope.task_key("governed"),
            &serde_json::to_string(&damaged).unwrap(),
            None,
        )
        .await
        .unwrap();
    assert!(legacy.list_tasks(&scope).await.unwrap().is_empty());
    // Losing the projection cannot permit legacy creation over accepted work.
    state.delete(&scope.task_key("governed")).await.unwrap();
    assert!(matches!(
        legacy
            .create_task(Task::new("governed", "prod", "acme"))
            .await,
        Err(TaskEngineError::NotFound(_))
    ));
}
