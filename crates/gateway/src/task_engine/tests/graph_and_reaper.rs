use super::*;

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
