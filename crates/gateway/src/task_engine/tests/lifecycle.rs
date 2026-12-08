use super::*;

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
