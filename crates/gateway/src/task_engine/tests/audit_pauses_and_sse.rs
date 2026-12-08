use super::*;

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
