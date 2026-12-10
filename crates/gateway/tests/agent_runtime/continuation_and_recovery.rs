use super::*;

#[tokio::test]
async fn governed_agent_runtime_publishes_task_transitions_to_the_shared_stream() {
    let fixture = Fixture::new(false).await;
    let (tx, mut rx) = tokio::sync::broadcast::channel(16);
    let runtime = fixture.runtime_with_stream(tx);
    fixture.accept(&runtime).await;
    let completed = runtime.resume(fixture.child.execution_id()).await.unwrap();
    assert_eq!(completed.task.status.state, TaskState::Completed);

    let mut states = Vec::new();
    while let Ok(event) = rx.try_recv() {
        assert_eq!(event.namespace, "city");
        assert_eq!(event.tenant, "tenant");
        assert_eq!(event.action_id.as_deref(), Some(completed.task.id.as_str()));
        if let StreamEventType::TaskTransitioned { to, .. } = event.event_type {
            states.push(to);
        }
    }
    assert_eq!(states, vec![TaskState::Working, TaskState::Completed]);
}

#[tokio::test]
async fn federated_agent_acceptance_requires_authenticated_resume_and_replays_after_revocation() {
    let fixture = Fixture::new(false).await;
    let runtime = fixture.runtime();
    let (signed, _trust, issuance) = signed_federated_message(&fixture).await;
    let mut tampered_value = serde_json::to_value(&fixture.message).unwrap();
    tampered_value["parts"][0]["text"] = serde_json::json!("different request");
    let tampered: TaskMessage = serde_json::from_value(tampered_value).unwrap();
    assert!(matches!(
        runtime.accept_federated(&signed, &tampered).await,
        Err(acteon_gateway::agent_runtime::AgentRuntimeError::Execution(
            GovernedProviderError::Ownership
        ))
    ));
    assert_eq!(fixture.counter.calls.load(Ordering::SeqCst), 0);
    let task = runtime
        .accept_federated(&signed, &fixture.message)
        .await
        .unwrap();
    let task_id = uuid::Uuid::parse_str(&task.id).unwrap();
    let acceptance_key = StateKey::new(
        "city",
        "tenant",
        KeyKind::Custom(ACCEPTANCE_KIND.into()),
        task.id.clone(),
    );
    let raw = fixture.state.get(&acceptance_key).await.unwrap().unwrap();
    assert!(accepted_agent_requires_federation_authentication(&raw).unwrap());
    let mut corrupted: serde_json::Value = serde_json::from_str(&raw).unwrap();
    corrupted["initial_task"]["history"][0]["parts"][0]["text"] =
        serde_json::json!("substituted after acceptance");
    corrupted["action"]["payload"]["a2a_message"]["parts"][0]["text"] =
        serde_json::json!("substituted after acceptance");
    let corrupted_action: Action = serde_json::from_value(corrupted["action"].clone()).unwrap();
    corrupted["reference"]["request_digest"] =
        serde_json::json!(governed_provider_input_digest(&corrupted_action).unwrap());
    fixture
        .state
        .set(&acceptance_key, &corrupted.to_string(), None)
        .await
        .unwrap();
    assert!(matches!(
        runtime.resume_federated(task_id, &signed).await,
        Err(acteon_gateway::agent_runtime::AgentRuntimeError::Conflict)
    ));
    fixture
        .state
        .set(&acceptance_key, &raw, None)
        .await
        .unwrap();
    assert!(matches!(
        runtime.resume(task_id).await,
        Err(acteon_gateway::agent_runtime::AgentRuntimeError::Invalid)
    ));
    let concurrent = fixture.runtime();
    let (left, right) = tokio::join!(
        runtime.resume_federated(task_id, &signed),
        concurrent.resume_federated(task_id, &signed)
    );
    assert_eq!(left.unwrap().task.status.state, TaskState::Completed);
    assert_eq!(right.unwrap().task.status.state, TaskState::Completed);
    assert_eq!(fixture.counter.calls.load(Ordering::SeqCst), 1);
    fixture
        .coordinator
        .revoke_federation_trust_evaluated(
            "revoke-foreign-key",
            "foreign-key-1",
            1,
            &issuance,
            &fixture.coordinator.snapshot().await.unwrap().stamp(),
            "foreign relationship ended",
            fixture.clock.as_ref(),
        )
        .await
        .unwrap();
    runtime
        .accept_federated(&signed, &fixture.message)
        .await
        .unwrap();
    let replay = runtime.resume_federated(task_id, &signed).await.unwrap();
    assert_eq!(replay.task.status.state, TaskState::Completed);
    assert_eq!(fixture.counter.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn input_response_runs_as_a_separately_governed_provider_continuation() {
    let f = Fixture::new(false).await;
    let (paused, challenge_id) = f.pause_first_invocation().await;
    let response = Fixture::continuation_response(&paused, &challenge_id, "Use policy sev-1.");
    let completed = f
        .runtime()
        .continue_input(f.child.execution_id(), &challenge_id, &response, &f.parent)
        .await
        .unwrap();
    assert_eq!(completed.task.status.state, TaskState::Completed);
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 2);
    let payloads = f.counter.payloads.lock().unwrap();
    assert_eq!(payloads[1]["a2a_message"]["messageId"], "response-1");
    assert_eq!(payloads[1]["a2a_continuation"]["challengeId"], challenge_id);
    assert_eq!(
        payloads[1]["a2a_history"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["parts"][0]["text"],
        "Use policy sev-1."
    );
    drop(payloads);
    let authority = f.coordinator.snapshot().await.unwrap();
    let continuation_id = uuid::Uuid::new_v5(&f.child.execution_id(), challenge_id.as_bytes());
    assert_eq!(
        authority.budget_parents[&continuation_id.to_string()],
        paused.id
    );
    assert_eq!(authority.roots[&continuation_id.to_string()].spent_units, 1);
}

#[tokio::test]
async fn continuation_waits_for_definitive_predecessor_completion() {
    let f = Fixture::new(false).await;
    f.counter.blocking.store(true, Ordering::SeqCst);
    let runtime = f.runtime();
    f.accept(&runtime).await;
    let id = f.child.execution_id();
    let running = tokio::spawn(async move { Box::pin(runtime.resume(id)).await });
    f.counter.entered.notified().await;
    let engine = TaskEngine::new(f.state.clone()).with_clock(f.clock.clone());
    let (paused, challenge) = engine
        .pause_for_human(
            &TaskScope::new("city", "tenant"),
            &id.to_string(),
            PauseKind::UserInput,
            Some("Which escalation policy should I use?".into()),
            None,
        )
        .await
        .unwrap();
    let response =
        Fixture::continuation_response(&paused, &challenge.approval_id, "Use policy sev-1.");
    assert!(
        f.runtime()
            .continue_input(id, &challenge.approval_id, &response, &f.parent)
            .await
            .is_err()
    );
    assert!(
        f.state
            .get(&StateKey::new(
                "city",
                "tenant",
                KeyKind::Custom(CONTINUATION_KIND.into()),
                id.to_string(),
            ))
            .await
            .unwrap()
            .is_none()
    );
    f.counter.blocking.store(false, Ordering::SeqCst);
    f.counter.release.add_permits(1);
    assert!(running.await.unwrap().is_err());
    let observed = f.runtime().observe(id).await.unwrap();
    assert_eq!(observed.task.status.state, TaskState::InputRequired);
    assert_eq!(
        observed.task.pending_approval_id.as_deref(),
        Some(challenge.approval_id.as_str())
    );
    let completed = f
        .runtime()
        .continue_input(id, &challenge.approval_id, &response, &f.parent)
        .await
        .unwrap();
    assert_eq!(completed.task.status.state, TaskState::Completed);
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn continuation_replay_and_concurrency_invoke_the_provider_once() {
    let f = Fixture::new(false).await;
    let (paused, challenge_id) = f.pause_first_invocation().await;
    let response = Fixture::continuation_response(&paused, &challenge_id, "Use policy sev-1.");
    let first = f.runtime();
    let second = f.runtime();
    let (left, right) = tokio::join!(
        first.continue_input(f.child.execution_id(), &challenge_id, &response, &f.parent,),
        second.continue_input(f.child.execution_id(), &challenge_id, &response, &f.parent,)
    );
    assert_eq!(left.unwrap().task.status.state, TaskState::Completed);
    assert_eq!(right.unwrap().task.status.state, TaskState::Completed);
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 2);
    let replay = f
        .runtime()
        .continue_input(f.child.execution_id(), &challenge_id, &response, &f.parent)
        .await
        .unwrap();
    assert_eq!(replay.task.status.state, TaskState::Completed);
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn durable_registered_continuation_recovers_after_a_lost_write_acknowledgement() {
    let f = Fixture::new(false).await;
    let (paused, challenge_id) = f.pause_first_invocation().await;
    let response = Fixture::continuation_response(&paused, &challenge_id, "Use policy sev-1.");
    f.state
        .fail_next(
            KeyKind::Custom(CONTINUATION_KIND.into()),
            WriteOperation::CheckAndSet,
            FaultTiming::After,
        )
        .unwrap();
    assert!(
        f.runtime()
            .continue_input(f.child.execution_id(), &challenge_id, &response, &f.parent,)
            .await
            .is_err()
    );
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 1);
    let pending = f.runtime().observe(f.child.execution_id()).await.unwrap();
    assert_eq!(pending.task.status.state, TaskState::InputRequired);
    assert!(pending.continuation_pending);
    let recovered = Box::pin(f.runtime().resume(f.child.execution_id()))
        .await
        .unwrap();
    assert_eq!(recovered.task.status.state, TaskState::Completed);
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn current_authority_is_rechecked_before_a_registered_response_leaves_its_pause() {
    let f = Fixture::new(false).await;
    let (paused, challenge_id) = f.pause_first_invocation().await;
    let response = Fixture::continuation_response(&paused, &challenge_id, "Use policy sev-1.");
    f.state
        .fail_next(
            KeyKind::Custom(CONTINUATION_KIND.into()),
            WriteOperation::CheckAndSet,
            FaultTiming::After,
        )
        .unwrap();
    assert!(
        f.runtime()
            .continue_input(f.child.execution_id(), &challenge_id, &response, &f.parent,)
            .await
            .is_err()
    );
    f.coordinator
        .change(
            "close-before-continuation",
            AuthorityChange::CancelExecution {
                execution_id: f.child.execution_id().to_string(),
            },
            "caller",
            "close accepted agent task",
        )
        .await
        .unwrap();
    assert!(
        Box::pin(f.runtime().resume(f.child.execution_id()))
            .await
            .is_err()
    );
    let task = TaskEngine::new(f.state.clone())
        .get_task(
            &TaskScope::new("city", "tenant"),
            &f.child.execution_id().to_string(),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(task.status.state, TaskState::InputRequired);
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn corrupt_registered_continuation_fails_before_task_or_provider_progress() {
    let f = Fixture::new(false).await;
    let (paused, challenge_id) = f.pause_first_invocation().await;
    let response = Fixture::continuation_response(&paused, &challenge_id, "Use policy sev-1.");
    f.state
        .fail_next(
            KeyKind::Custom(CONTINUATION_KIND.into()),
            WriteOperation::CheckAndSet,
            FaultTiming::After,
        )
        .unwrap();
    assert!(
        f.runtime()
            .continue_input(f.child.execution_id(), &challenge_id, &response, &f.parent,)
            .await
            .is_err()
    );
    let key = StateKey::new(
        "city",
        "tenant",
        KeyKind::Custom(CONTINUATION_KIND.into()),
        f.child.execution_id().to_string(),
    );
    let mut corrupt: serde_json::Value =
        serde_json::from_str(&f.state.get(&key).await.unwrap().unwrap()).unwrap();
    corrupt["prior_task"]["history"][0]["parts"][0]["text"] =
        serde_json::json!("substituted history");
    f.state.set(&key, &corrupt.to_string(), None).await.unwrap();
    assert!(
        Box::pin(f.runtime().resume(f.child.execution_id()))
            .await
            .is_err()
    );
    let task = TaskEngine::new(f.state.clone())
        .get_task(
            &TaskScope::new("city", "tenant"),
            &f.child.execution_id().to_string(),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(task.status.state, TaskState::InputRequired);
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn continuation_rejects_a_different_response_and_a_different_requester() {
    let f = Fixture::new(false).await;
    let (paused, challenge_id) = f.pause_first_invocation().await;
    let response = Fixture::continuation_response(&paused, &challenge_id, "Use policy sev-1.");
    let other = Fixture::continuation_response(&paused, &challenge_id, "Use policy sev-2.");
    assert!(
        f.runtime()
            .continue_input(f.child.execution_id(), &challenge_id, &response, &f.child,)
            .await
            .is_err()
    );
    f.runtime()
        .continue_input(f.child.execution_id(), &challenge_id, &response, &f.parent)
        .await
        .unwrap();
    assert!(
        f.runtime()
            .continue_input(f.child.execution_id(), &challenge_id, &other, &f.parent,)
            .await
            .is_err()
    );
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 2);
}
#[tokio::test]
async fn accepted_task_executes_under_recipient_authority_and_shared_sponsorship() {
    let f = Fixture::new(false).await;
    let runtime = f.runtime();
    let task = f.accept(&runtime).await;
    assert_eq!(task.id, f.child.execution_id().to_string());
    assert_eq!(task.status.state, TaskState::Submitted);
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 0);
    let result = Box::pin(runtime.resume(f.child.execution_id()))
        .await
        .unwrap();
    assert_eq!(result.task.status.state, TaskState::Completed);
    assert_eq!(result.task.artifacts.len(), 1);
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 1);
    let state = f.coordinator.snapshot().await.unwrap();
    assert_eq!(
        state.roots[&f.parent.execution_id().to_string()].spent_units,
        1
    );
    assert_eq!(
        state.roots[&f.child.execution_id().to_string()].spent_units,
        1
    );
    assert_eq!(state.roots.len(), 2);
}
#[tokio::test]
async fn replacement_runtime_replays_original_task_and_result_without_a_new_call() {
    let f = Fixture::new(false).await;
    let first = f.runtime();
    f.accept(&first).await;
    Box::pin(first.resume(f.child.execution_id()))
        .await
        .unwrap();
    let replacement = f.runtime();
    let replay = f.accept(&replacement).await;
    assert_eq!(replay.status.state, TaskState::Completed);
    let result = Box::pin(replacement.resume(f.child.execution_id()))
        .await
        .unwrap();
    assert_eq!(result.task.status.state, TaskState::Completed);
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn governed_acceptance_materializes_initial_push_config_atomically_and_binds_replay() {
    let f = Fixture::new(false).await;
    let task_id = f.child.execution_id().to_string();
    let config = acteon_core::TaskPushNotificationConfig::new(
        "inline-callback",
        &task_id,
        "city",
        "tenant",
        "https://callbacks.example/a2a",
    );
    let runtime = f.runtime();
    runtime
        .accept_with_push_configs(
            &f.child,
            &permits("worker"),
            &f.message,
            vec![config.clone()],
        )
        .await
        .unwrap();

    let engine = TaskEngine::new(f.state.clone()).with_clock(f.clock.clone());
    let stored = engine
        .get_push_config(
            &TaskScope::new("city", "tenant"),
            &task_id,
            "inline-callback",
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.url, config.url);

    // Timestamp differences do not change the immutable callback intent, so a
    // normal retried request replays the accepted task.
    let equivalent = acteon_core::TaskPushNotificationConfig::new(
        "inline-callback",
        &task_id,
        "city",
        "tenant",
        "https://callbacks.example/a2a",
    );
    f.runtime()
        .accept_with_push_configs(&f.child, &permits("worker"), &f.message, vec![equivalent])
        .await
        .unwrap();

    let mut changed = config;
    changed.url = "https://attacker.example/a2a".into();
    assert!(matches!(
        f.runtime()
            .accept_with_push_configs(&f.child, &permits("worker"), &f.message, vec![changed],)
            .await,
        Err(acteon_gateway::agent_runtime::AgentRuntimeError::Conflict)
    ));
}
#[tokio::test]
async fn lost_acceptance_or_task_acknowledgement_recovers_the_original_identity() {
    for kind in [KeyKind::Custom(ACCEPTANCE_KIND.into()), KeyKind::A2aTask] {
        let f = Fixture::new(false).await;
        let runtime = f.runtime();
        f.state
            .fail_next(kind, WriteOperation::CheckAndSet, FaultTiming::After)
            .unwrap();
        assert!(
            runtime
                .accept(&f.child, &permits("worker"), &f.message)
                .await
                .is_err()
        );
        let replay = f.accept(&f.runtime()).await;
        assert_eq!(replay.id, f.child.execution_id().to_string());
        assert_eq!(f.counter.calls.load(Ordering::SeqCst), 0);
        let result = Box::pin(f.runtime().resume(f.child.execution_id()))
            .await
            .unwrap();
        assert_eq!(result.task.status.state, TaskState::Completed);
        assert_eq!(f.counter.calls.load(Ordering::SeqCst), 1);
    }
}
#[tokio::test]
async fn missing_task_projection_is_repaired_from_known_execution_evidence() {
    let f = Fixture::new(false).await;
    let runtime = f.runtime();
    f.accept(&runtime).await;
    Box::pin(runtime.resume(f.child.execution_id()))
        .await
        .unwrap();
    f.state
        .delete(&StateKey::new(
            "city",
            "tenant",
            KeyKind::A2aTask,
            f.child.execution_id().to_string(),
        ))
        .await
        .unwrap();
    let result = Box::pin(f.runtime().resume(f.child.execution_id()))
        .await
        .unwrap();
    assert_eq!(result.task.status.state, TaskState::Completed);
    assert_eq!(result.task.artifacts.len(), 1);
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 1);
}
#[tokio::test]
async fn ambiguous_provider_result_remains_unresolved_across_restart_and_reaping() {
    let f = Fixture::new(true).await;
    let runtime = f.runtime();
    f.accept(&runtime).await;
    let result = Box::pin(runtime.resume(f.child.execution_id()))
        .await
        .unwrap();
    assert_eq!(result.task.status.state, TaskState::Working);
    assert!(matches!(
        result.execution.unwrap().status,
        GovernedProviderStatus::ReconciliationRequired { .. }
    ));
    f.clock.advance_to(Duration::from_secs(120)).unwrap();
    let engine = TaskEngine::new(f.state.clone()).with_clock(f.clock.clone());
    assert!(
        engine
            .fail_if_stale(
                &TaskScope::new("city", "tenant"),
                &f.child.execution_id().to_string(),
                f.clock.now()
            )
            .await
            .unwrap()
            .is_none()
    );
    let recovered = Box::pin(f.runtime().resume(f.child.execution_id()))
        .await
        .unwrap();
    assert_eq!(recovered.task.status.state, TaskState::Working);
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 1);
    let state = f.coordinator.snapshot().await.unwrap();
    assert_eq!(
        state.roots[&f.parent.execution_id().to_string()].active_attempts,
        1
    );
    assert_eq!(
        state.roots[&f.child.execution_id().to_string()].active_attempts,
        1
    );
}
#[tokio::test]
async fn cancellation_offboarding_or_closure_before_resume_refuses_the_provider_start() {
    for cause in ["cancel", "offboard", "close"] {
        let f = Fixture::new(false).await;
        let runtime = f.runtime();
        f.accept(&runtime).await;
        let change = match cause {
            "cancel" => AuthorityChange::CancelExecution {
                execution_id: f.parent.execution_id().to_string(),
            },
            "offboard" => AuthorityChange::RevokeSubject {
                subject: "caller".into(),
            },
            _ => AuthorityChange::CloseResource {
                resource: resource(ResourceKind::Agent, "notifier"),
            },
        };
        f.coordinator
            .change("intervene", change, "operator", cause)
            .await
            .unwrap();
        assert!(
            Box::pin(runtime.resume(f.child.execution_id()))
                .await
                .is_err()
        );
        assert_eq!(f.counter.calls.load(Ordering::SeqCst), 0);
        assert!(f.coordinator.snapshot().await.unwrap().starts.is_empty());
    }
}
#[tokio::test]
async fn substituted_input_or_original_agent_binding_cannot_be_accepted() {
    let f = Fixture::new(false).await;
    let runtime = f.runtime();
    let other = TaskMessage::text("request-1", TaskRole::User, "Different operation");
    assert!(
        runtime
            .accept(&f.child, &permits("worker"), &other)
            .await
            .is_err()
    );
    let mut card = f.card.clone();
    card.version = "v2".into();
    let substituted = Fixture::create_runtime(
        f.state.clone(),
        f.coordinator.clone(),
        f.contexts.clone(),
        f.clock.clone(),
        &card,
        &f.bound,
    );
    assert!(
        substituted
            .accept(&f.child, &permits("worker"), &f.message)
            .await
            .is_err()
    );
    assert!(
        f.state
            .get(&StateKey::new(
                "city",
                "tenant",
                KeyKind::Custom(ACCEPTANCE_KIND.into()),
                f.child.execution_id().to_string()
            ))
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 0);
}
#[tokio::test]
async fn concurrent_resumes_share_one_governed_execution() {
    let f = Fixture::new(false).await;
    let first = f.runtime();
    let second = f.runtime();
    f.accept(&first).await;
    let (a, b) = tokio::join!(
        Box::pin(first.resume(f.child.execution_id())),
        Box::pin(second.resume(f.child.execution_id()))
    );
    assert!(a.is_ok(), "first runtime failed");
    assert!(b.is_ok(), "second runtime failed");
    let final_result = Box::pin(f.runtime().resume(f.child.execution_id()))
        .await
        .unwrap();
    assert_eq!(final_result.task.status.state, TaskState::Completed);
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_second_runtime_observes_the_actual_in_flight_attempt_without_calling_again() {
    let f = Fixture::new(false).await;
    f.counter.blocking.store(true, Ordering::SeqCst);
    let first = f.runtime();
    f.accept(&first).await;
    let id = f.child.execution_id();
    let running = tokio::spawn(async move { Box::pin(first.resume(id)).await });
    f.counter.entered.notified().await;
    let observed = Box::pin(f.runtime().resume(id)).await.unwrap();
    assert_eq!(observed.task.status.state, TaskState::Working);
    assert!(matches!(
        observed.execution.unwrap().status,
        GovernedProviderStatus::InFlight { .. }
    ));
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 1);
    f.counter.release.add_permits(1);
    assert_eq!(
        running.await.unwrap().unwrap().task.status.state,
        TaskState::Completed
    );
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_forged_terminal_task_projection_cannot_certify_a_provider_outcome() {
    let f = Fixture::new(false).await;
    let runtime = f.runtime();
    f.accept(&runtime).await;
    let key = StateKey::new(
        "city",
        "tenant",
        KeyKind::A2aTask,
        f.child.execution_id().to_string(),
    );
    let original = f.state.get(&key).await.unwrap().unwrap();
    let mut stored: serde_json::Value = serde_json::from_str(&original).unwrap();
    let mut task: acteon_core::Task = serde_json::from_value(stored["task"].clone()).unwrap();
    task.status.state = TaskState::Completed;
    stored["task"] = serde_json::to_value(&task).unwrap();
    f.state.set(&key, &stored.to_string(), None).await.unwrap();
    assert!(
        Box::pin(runtime.resume(f.child.execution_id()))
            .await
            .is_err()
    );
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 0);
    f.state.set(&key, &original, None).await.unwrap();
    Box::pin(runtime.resume(f.child.execution_id()))
        .await
        .unwrap();
    let mut stored: serde_json::Value =
        serde_json::from_str(&f.state.get(&key).await.unwrap().unwrap()).unwrap();
    let mut task: acteon_core::Task = serde_json::from_value(stored["task"].clone()).unwrap();
    task.status.state = TaskState::Failed;
    stored["task"] = serde_json::to_value(&task).unwrap();
    f.state.set(&key, &stored.to_string(), None).await.unwrap();
    assert!(
        Box::pin(runtime.resume(f.child.execution_id()))
            .await
            .is_err()
    );
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn recipient_acceptance_can_queue_behind_the_senders_single_active_slot() {
    use acteon_governance::{AttemptStatus, StartRegistration, permit::PermittedAttempt};
    let f = Fixture::new(false).await;
    let ingress = AcceptedEffect {
        operation: "agent.invoke".into(),
        resources: std::iter::once(resource(ResourceKind::Agent, "notifier"))
            .chain(f.bound.effect().resources.iter().cloned())
            .collect(),
    };
    let StartRegistration::New(sender) = f
        .coordinator
        .register_permitted_attempt(PermittedAttempt {
            id: "sender",
            context: &f.parent,
            permits: &permits("caller"),
            effect: &ingress,
            request_digest: f.parent.reference().unwrap().request_digest(),
            units: 1,
            clock: f.clock.as_ref(),
        })
        .await
        .unwrap()
    else {
        panic!("new sender attempt")
    };
    let runtime = f.runtime();
    let message = TaskMessage::text("request-2", TaskRole::User, "A queued notification");
    let action = runtime.prepare_message(&message).unwrap();
    let mut recipient = admission(&f.coordinator, "worker", vec![f.bound.effect().clone()]).await;
    recipient.binding.request_digest = governed_provider_input_digest(&action).unwrap();
    let binding = Fixture::binding(&f.card, &f.bound);
    let child = f
        .contexts
        .capture_delegated_child(DelegatedContextAdmission {
            admission_key: "queued-notification",
            parent: &f.parent,
            parent_permits: &permits("caller"),
            grant: reference("service"),
            binding_digest: binding.digest(),
            recipient,
            recipient_permits: &permits("worker"),
            credential: credential("worker"),
            representation: None,
            intent_effects: vec![f.bound.effect().clone()],
            onward_grants: vec![],
            limits: limits(),
            clock: f.clock.as_ref(),
        })
        .await
        .unwrap();
    let accepted = runtime
        .accept(&child, &permits("worker"), &message)
        .await
        .unwrap();
    assert_eq!(accepted.status.state, TaskState::Submitted);
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 0);
    let occupied = f.coordinator.snapshot().await.unwrap();
    assert_eq!(occupied.starts.len(), 1);
    assert_eq!(
        occupied.roots[&f.parent.execution_id().to_string()].active_attempts,
        1
    );
    assert_eq!(
        occupied.roots[&child.execution_id().to_string()].active_attempts,
        0
    );
    assert!(
        Box::pin(runtime.resume(child.execution_id()))
            .await
            .is_err()
    );
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 0);
    f.coordinator
        .settle("sender", &sender.token, AttemptStatus::Settled)
        .await
        .unwrap();
    let completed = Box::pin(runtime.resume(child.execution_id()))
        .await
        .unwrap();
    assert_eq!(completed.task.status.state, TaskState::Completed);
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 1);
    let final_state = f.coordinator.snapshot().await.unwrap();
    assert_eq!(
        final_state.roots[&f.parent.execution_id().to_string()].spent_units,
        2
    );
    assert_eq!(
        final_state.roots[&f.parent.execution_id().to_string()].active_attempts,
        0
    );
}
