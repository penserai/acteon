use super::*;

#[tokio::test]
async fn queue_admission_still_refuses_current_revocation_and_exhausted_units() {
    use acteon_governance::{AttemptStatus, StartRegistration, permit::PermittedAttempt};
    for reason in ["offboard", "units"] {
        let f = Fixture::new(false).await;
        if reason == "offboard" {
            f.coordinator
                .change(
                    "offboard",
                    AuthorityChange::RevokeSubject {
                        subject: "caller".into(),
                    },
                    "operator",
                    "offboard",
                )
                .await
                .unwrap();
        } else {
            let ingress = AcceptedEffect {
                operation: "agent.invoke".into(),
                resources: std::iter::once(resource(ResourceKind::Agent, "notifier"))
                    .chain(f.bound.effect().resources.iter().cloned())
                    .collect(),
            };
            for ordinal in 0..3 {
                let id = format!("consume-{ordinal}");
                let StartRegistration::New(start) = f
                    .coordinator
                    .register_permitted_attempt(PermittedAttempt {
                        id: &id,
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
                    panic!("new attempt")
                };
                f.coordinator
                    .settle(&id, &start.token, AttemptStatus::Settled)
                    .await
                    .unwrap();
            }
        }
        assert!(
            f.runtime()
                .accept(&f.child, &permits("worker"), &f.message)
                .await
                .is_err()
        );
        assert_eq!(f.counter.calls.load(Ordering::SeqCst), 0);
        assert!(
            f.state
                .get(&StateKey::new(
                    "city",
                    "tenant",
                    KeyKind::A2aTask,
                    f.child.execution_id().to_string()
                ))
                .await
                .unwrap()
                .is_none()
        );
    }
}

#[tokio::test]
async fn copied_acceptance_and_substituted_task_identity_are_refused() {
    let f = Fixture::new(false).await;
    let runtime = f.runtime();
    let task = f.accept(&runtime).await;
    let acceptance_key = StateKey::new(
        "city",
        "tenant",
        KeyKind::Custom(ACCEPTANCE_KIND.into()),
        &task.id,
    );
    let copied_id = uuid::Uuid::new_v4();
    let copied_key = StateKey::new(
        "city",
        "tenant",
        KeyKind::Custom(ACCEPTANCE_KIND.into()),
        copied_id.to_string(),
    );
    let raw = f.state.get(&acceptance_key).await.unwrap().unwrap();
    f.state.set(&copied_key, &raw, None).await.unwrap();
    assert!(Box::pin(runtime.resume(copied_id)).await.is_err());
    let mut forged_acceptance: serde_json::Value = serde_json::from_str(&raw).unwrap();
    forged_acceptance["initial_task"]["metadata"]["acteon_governed_execution"]["execution_id"] =
        serde_json::json!(copied_id);
    f.state
        .set(&acceptance_key, &forged_acceptance.to_string(), None)
        .await
        .unwrap();
    assert!(
        Box::pin(runtime.resume(f.child.execution_id()))
            .await
            .is_err()
    );
    f.state.set(&acceptance_key, &raw, None).await.unwrap();
    let key = StateKey::new("city", "tenant", KeyKind::A2aTask, &task.id);
    for field in ["id", "namespace", "tenant", "contextId"] {
        let mut forged = serde_json::to_value(&task).unwrap();
        forged[field] = serde_json::json!("substituted");
        f.state.set(&key, &forged.to_string(), None).await.unwrap();
        assert!(
            Box::pin(runtime.resume(f.child.execution_id()))
                .await
                .is_err(),
            "{field}"
        );
        assert!(
            runtime
                .accept(&f.child, &permits("worker"), &f.message)
                .await
                .is_err(),
            "{field}"
        );
    }
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 0);
    assert!(f.coordinator.snapshot().await.unwrap().starts.is_empty());
}

#[tokio::test]
async fn terminal_result_is_repaired_from_execution_evidence_on_resume_and_accept_replay() {
    let f = Fixture::new(false).await;
    let runtime = f.runtime();
    let task = f.accept(&runtime).await;
    let original = Box::pin(runtime.resume(f.child.execution_id()))
        .await
        .unwrap()
        .task;
    let key = StateKey::new("city", "tenant", KeyKind::A2aTask, &task.id);
    for accept_replay in [false, true] {
        let mut forged = original.clone();
        forged.artifacts[0].parts = vec![acteon_core::TaskPart::data(
            serde_json::json!({"forged":true}),
        )];
        f.state
            .set(&key, &serde_json::to_string(&forged).unwrap(), None)
            .await
            .unwrap();
        let repaired = if accept_replay {
            f.accept(&runtime).await
        } else {
            Box::pin(runtime.resume(f.child.execution_id()))
                .await
                .unwrap()
                .task
        };
        assert_eq!(
            serde_json::to_value(&repaired.artifacts).unwrap(),
            serde_json::to_value(&original.artifacts).unwrap()
        );
    }
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn removing_projection_metadata_does_not_let_the_reaper_certify_uncertain_work() {
    let f = Fixture::new(true).await;
    let runtime = f.runtime();
    let task = f.accept(&runtime).await;
    let mut unresolved = Box::pin(runtime.resume(f.child.execution_id()))
        .await
        .unwrap()
        .task;
    unresolved.metadata.clear();
    let key = StateKey::new("city", "tenant", KeyKind::A2aTask, &task.id);
    f.state
        .set(&key, &serde_json::to_string(&unresolved).unwrap(), None)
        .await
        .unwrap();
    let later = f.clock.now() + chrono::Duration::days(8);
    assert!(
        TaskEngine::new(f.state.clone())
            .fail_if_stale(&TaskScope::new("city", "tenant"), &task.id, later)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        f.coordinator.snapshot().await.unwrap().roots[&f.parent.execution_id().to_string()]
            .active_attempts,
        1
    );
}

#[tokio::test]
#[ignore = "requires ACTEON_GOVERNANCE_REDIS_URL; isolated UUID prefix"]
async fn independent_redis_runtime_recovers_lost_acceptance_and_known_or_uncertain_results() {
    use acteon_state_redis::{RedisConfig, RedisStateStore};
    for ambiguous in [false, true] {
        let settings = RedisConfig {
            url: std::env::var("ACTEON_GOVERNANCE_REDIS_URL").unwrap(),
            prefix: format!("agent-runtime-{}", uuid::Uuid::new_v4()),
            ..Default::default()
        };
        let primary: Arc<dyn StateStore> = Arc::new(RedisStateStore::new(&settings).unwrap());
        let peer: Arc<dyn StateStore> = Arc::new(RedisStateStore::new(&settings).unwrap());
        let f = Fixture::new_with_state(Arc::new(FaultStore::new(primary)), ambiguous).await;
        let coordinator = AuthorityCoordinator::connect(peer.clone(), "city", "tenant")
            .await
            .unwrap();
        let contexts = Arc::new(
            TrustedContextStore::new(
                peer.clone(),
                coordinator.clone(),
                "city-domain".into(),
                "key".into(),
                vec![ContextSigningKey::new("key".into(), vec![7; 32]).unwrap()],
            )
            .unwrap(),
        );
        let replacement = Fixture::create_runtime(
            peer.clone(),
            coordinator.clone(),
            contexts.clone(),
            f.clock.clone(),
            &f.card,
            &f.bound,
        );
        let runtime = f.runtime();
        f.state
            .fail_next(
                KeyKind::Custom(ACCEPTANCE_KIND.into()),
                WriteOperation::CheckAndSet,
                FaultTiming::After,
            )
            .unwrap();
        assert!(
            runtime
                .accept(&f.child, &permits("worker"), &f.message)
                .await
                .is_err()
        );
        let recovered = contexts
            .recover_reference_for_observation(&f.child.reference().unwrap())
            .await
            .unwrap();
        let task = replacement
            .accept(&recovered, &permits("worker"), &f.message)
            .await
            .unwrap();
        assert_eq!(task.id, f.child.execution_id().to_string());
        Box::pin(runtime.resume(f.child.execution_id()))
            .await
            .unwrap();
        let replay = Box::pin(replacement.resume(f.child.execution_id()))
            .await
            .unwrap();
        let expected = if ambiguous {
            TaskState::Working
        } else {
            TaskState::Completed
        };
        assert_eq!(replay.task.status.state, expected);
        assert_eq!(f.counter.calls.load(Ordering::SeqCst), 1);
        let snapshot = coordinator.snapshot().await.unwrap();
        assert_eq!(snapshot.roots.len(), 2);
        assert_eq!(
            snapshot.roots[&f.parent.execution_id().to_string()].spent_units,
            1
        );
        assert_eq!(
            snapshot.roots[&f.parent.execution_id().to_string()].active_attempts,
            u64::from(ambiguous)
        );
        if ambiguous {
            assert!(matches!(
                replay.execution.unwrap().status,
                GovernedProviderStatus::ReconciliationRequired { .. }
            ));
        }
    }
}

#[tokio::test]
#[ignore = "requires ACTEON_GOVERNANCE_REDIS_URL; independent configured Redis clients"]
async fn independent_redis_runtime_recovers_registered_input_continuation() {
    use acteon_state_redis::{RedisConfig, RedisStateStore};
    let config = RedisConfig {
        url: std::env::var("ACTEON_GOVERNANCE_REDIS_URL").unwrap(),
        prefix: format!("agent-continuation-{}", uuid::Uuid::new_v4()),
        ..Default::default()
    };
    let writer: Arc<dyn StateStore> = Arc::new(RedisStateStore::new(&config).unwrap());
    let reader: Arc<dyn StateStore> = Arc::new(RedisStateStore::new(&config).unwrap());
    independent_clients_recover_registered_continuation(writer, reader).await;
}

#[tokio::test]
#[ignore = "requires DATABASE_URL; independent configured PostgreSQL clients"]
async fn independent_postgres_runtime_recovers_registered_input_continuation() {
    use acteon_state_postgres::{PostgresConfig, PostgresStateStore};
    use futures::FutureExt;
    let config = PostgresConfig {
        url: std::env::var("DATABASE_URL").unwrap(),
        table_prefix: format!("agent_continuation_{}_", uuid::Uuid::new_v4().simple()),
        ..Default::default()
    };
    let writer: Arc<dyn StateStore> =
        Arc::new(PostgresStateStore::new(config.clone()).await.unwrap());
    let reader: Arc<dyn StateStore> =
        Arc::new(PostgresStateStore::new(config.clone()).await.unwrap());
    let result = std::panic::AssertUnwindSafe(independent_clients_recover_registered_continuation(
        writer, reader,
    ))
    .catch_unwind()
    .await;
    let pool = sqlx::PgPool::connect(&config.url).await.unwrap();
    for suffix in ["state", "locks", "timeout_index", "chain_ready_index"] {
        sqlx::query(&format!(
            "DROP TABLE public.{}{suffix}",
            config.table_prefix
        ))
        .execute(&pool)
        .await
        .unwrap();
    }
    pool.close().await;
    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[tokio::test]
async fn observation_retains_original_source_without_starting_even_after_source_revocation() {
    let f = Fixture::new(false).await;
    let runtime = f.runtime();
    let task = f.accept(&runtime).await;
    let source = runtime
        .source_context(f.child.execution_id())
        .await
        .unwrap();
    assert_eq!(source.reference().unwrap(), f.parent.reference().unwrap());
    f.coordinator
        .change(
            "source-offboard",
            AuthorityChange::RevokeSubject {
                subject: "caller".into(),
            },
            "operator",
            "offboard",
        )
        .await
        .unwrap();
    let observed = runtime.observe(f.child.execution_id()).await.unwrap();
    assert_eq!(observed.task.id, task.id);
    assert_eq!(observed.task.status.state, TaskState::Submitted);
    assert!(observed.execution.is_none());
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 0);
    assert!(
        Box::pin(runtime.resume(f.child.execution_id()))
            .await
            .is_err()
    );
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn observation_rejects_fake_terminal_projection_and_repairs_known_result_without_execution() {
    let f = Fixture::new(false).await;
    let runtime = f.runtime();
    let task = f.accept(&runtime).await;
    let key = StateKey::new("city", "tenant", KeyKind::A2aTask, &task.id);
    let mut fake = task.clone();
    fake.status.state = TaskState::Completed;
    f.state
        .set(&key, &serde_json::to_string(&fake).unwrap(), None)
        .await
        .unwrap();
    assert!(runtime.observe(f.child.execution_id()).await.is_err());
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 0);
    f.state
        .set(&key, &serde_json::to_string(&task).unwrap(), None)
        .await
        .unwrap();
    let original = Box::pin(runtime.resume(f.child.execution_id()))
        .await
        .unwrap();
    f.state.delete(&key).await.unwrap();
    let observed = runtime.observe(f.child.execution_id()).await.unwrap();
    assert_eq!(observed.task.status.state, TaskState::Completed);
    assert_eq!(
        serde_json::to_value(&observed.task.artifacts).unwrap(),
        serde_json::to_value(&original.task.artifacts).unwrap()
    );
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn requester_stop_is_durable_idempotent_and_prevents_queued_effects() {
    let f = Fixture::new(false).await;
    let runtime = f.runtime();
    f.accept(&runtime).await;
    // A recipient's own context cannot substitute for its original source.
    assert!(
        runtime
            .stop(f.child.execution_id(), &f.child)
            .await
            .is_err()
    );
    assert!(
        !f.coordinator.snapshot().await.unwrap().roots[&f.child.execution_id().to_string()]
            .cancelled
    );
    let stopped = runtime
        .stop(f.child.execution_id(), &f.parent)
        .await
        .unwrap();
    assert!(stopped.future_starts_blocked);
    assert!(stopped.cancellation_confirmed);
    assert_eq!(stopped.task.status.state, TaskState::Canceled);
    let generation = f.coordinator.snapshot().await.unwrap().generation;
    let restarted = f.runtime();
    assert!(
        restarted
            .stop(f.child.execution_id(), &f.parent)
            .await
            .unwrap()
            .future_starts_blocked
    );
    assert_eq!(
        f.coordinator.snapshot().await.unwrap().generation,
        generation
    );
    let replayed = Box::pin(restarted.resume(f.child.execution_id()))
        .await
        .unwrap();
    assert_eq!(replayed.task.status.state, TaskState::Canceled);
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 0);
    let state = f.coordinator.snapshot().await.unwrap();
    assert!(state.starts.is_empty());
    assert!(!state.roots[&f.parent.execution_id().to_string()].cancelled);
    assert!(
        restarted
            .observe(f.child.execution_id())
            .await
            .unwrap()
            .future_starts_blocked
    );
}

#[tokio::test]
async fn requester_stop_preserves_uncertain_delivery_and_shared_capacity() {
    let f = Fixture::new(true).await;
    let runtime = f.runtime();
    f.accept(&runtime).await;
    Box::pin(runtime.resume(f.child.execution_id()))
        .await
        .unwrap();
    let stopped = runtime
        .stop(f.child.execution_id(), &f.parent)
        .await
        .unwrap();
    assert!(stopped.future_starts_blocked);
    assert_eq!(
        stopped.provider_abort,
        Some(ProviderAbortStatus::RestrictedOnly)
    );
    assert_eq!(stopped.task.status.state, TaskState::Working);
    let restarted = f.runtime();
    let observed = Box::pin(restarted.resume(f.child.execution_id()))
        .await
        .unwrap();
    assert!(observed.future_starts_blocked);
    assert!(matches!(
        observed.execution.unwrap().status,
        GovernedProviderStatus::ReconciliationRequired { .. }
    ));
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 1);
    let state = f.coordinator.snapshot().await.unwrap();
    for id in [f.parent.execution_id(), f.child.execution_id()] {
        assert_eq!(state.roots[&id.to_string()].active_attempts, 1);
        assert_eq!(state.roots[&id.to_string()].spent_units, 1);
    }
}

#[tokio::test]
async fn requester_stop_reports_only_reconciliation_verified_provider_abort() {
    let f = Fixture::new(false).await;
    f.counter.blocking.store(true, Ordering::SeqCst);
    let aborter = Arc::new(FinalityAbort {
        calls: AtomicUsize::new(0),
    });
    let runtime = f
        .runtime()
        .with_trusted_provider_abort(aborter.clone(), finality_verifier())
        .unwrap();
    f.accept(&runtime).await;
    let id = f.child.execution_id();
    let running = tokio::spawn(async move { Box::pin(runtime.resume(id)).await });
    f.counter.entered.notified().await;
    let stopped = f
        .runtime()
        .with_trusted_provider_abort(aborter.clone(), finality_verifier())
        .unwrap()
        .stop(id, &f.parent)
        .await
        .unwrap();
    assert!(matches!(
        stopped.provider_abort,
        Some(ProviderAbortStatus::Reconciled { .. })
    ));
    assert!(stopped.cancellation_confirmed);
    assert_eq!(stopped.task.status.state, TaskState::Canceled);
    assert_eq!(aborter.calls.load(Ordering::SeqCst), 1);
    f.counter.release.add_permits(1);
    let late = running.await.unwrap().unwrap();
    assert_eq!(late.task.status.state, TaskState::Canceled);
    assert_eq!(aborter.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn requester_stop_racing_delivered_work_does_not_replace_its_known_result() {
    let f = Fixture::new(false).await;
    f.counter.blocking.store(true, Ordering::SeqCst);
    let runtime = f.runtime();
    f.accept(&runtime).await;
    let id = f.child.execution_id();
    let running = tokio::spawn(async move { Box::pin(runtime.resume(id)).await });
    f.counter.entered.notified().await;
    let stopped = f.runtime().stop(id, &f.parent).await.unwrap();
    assert!(stopped.future_starts_blocked);
    assert_eq!(stopped.task.status.state, TaskState::Working);
    assert_eq!(
        f.coordinator.snapshot().await.unwrap().roots[&id.to_string()].active_attempts,
        1
    );
    f.counter.release.add_permits(1);
    let completed = running.await.unwrap().unwrap();
    assert!(completed.future_starts_blocked);
    assert_eq!(completed.task.status.state, TaskState::Completed);
    assert_eq!(completed.task.artifacts.len(), 1);
    let replay = f.runtime().stop(id, &f.parent).await.unwrap();
    assert_eq!(replay.task.status.state, TaskState::Completed);
    assert_eq!(replay.task.artifacts.len(), 1);
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        f.coordinator.snapshot().await.unwrap().roots[&id.to_string()].active_attempts,
        0
    );
}

#[tokio::test]
async fn requester_stop_recovers_a_lost_control_write_acknowledgement() {
    for timing in [FaultTiming::Before, FaultTiming::After] {
        let f = Fixture::new(false).await;
        let runtime = f.runtime();
        f.accept(&runtime).await;
        f.state
            .fail_next(
                KeyKind::Custom(acteon_governance::COORDINATOR_KIND.into()),
                WriteOperation::CompareAndSwap,
                timing,
            )
            .unwrap();
        assert!(
            runtime
                .stop(f.child.execution_id(), &f.parent)
                .await
                .is_err()
        );
        let persisted = f.coordinator.snapshot().await.unwrap();
        assert_eq!(
            persisted.roots[&f.child.execution_id().to_string()].cancelled,
            timing == FaultTiming::After
        );
        let replacement = f.runtime();
        assert!(
            replacement
                .stop(f.child.execution_id(), &f.parent)
                .await
                .unwrap()
                .future_starts_blocked
        );
        let replayed = Box::pin(replacement.resume(f.child.execution_id()))
            .await
            .unwrap();
        assert_eq!(replayed.task.status.state, TaskState::Canceled);
        assert_eq!(f.counter.calls.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn simultaneous_requester_stops_publish_one_control_event() {
    let f = Fixture::new(false).await;
    let first = f.runtime();
    let second = f.runtime();
    f.accept(&first).await;
    let generation = f.coordinator.snapshot().await.unwrap().generation;
    let (a, b) = tokio::join!(
        first.stop(f.child.execution_id(), &f.parent),
        second.stop(f.child.execution_id(), &f.parent),
    );
    assert!(a.unwrap().future_starts_blocked);
    assert!(b.unwrap().future_starts_blocked);
    let snapshot = f.coordinator.snapshot().await.unwrap();
    assert_eq!(snapshot.generation, generation + 1);
    assert_eq!(
        snapshot
            .changes
            .values()
            .filter(|r| matches!(r.change, AuthorityChange::CancelExecution { .. }))
            .count(),
        1
    );
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 0);
}
#[tokio::test]
async fn registry_retirement_and_new_binding_block_old_accepted_provider_starts() {
    let f = Fixture::new(false).await;
    let runtime = f.runtime();
    qualify_registry_fixture(&f, 1, runtime.binding_digest().into()).await;
    f.accept(&runtime).await;
    retire_registry_fixture(&f).await;
    assert!(
        Box::pin(f.runtime().resume(f.child.execution_id()))
            .await
            .is_err()
    );
    qualify_registry_fixture(&f, 2, "c".repeat(64)).await;
    assert!(
        Box::pin(f.runtime().resume(f.child.execution_id()))
            .await
            .is_err()
    );
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 0);
    assert!(f.coordinator.snapshot().await.unwrap().starts.is_empty());
    // Restriction does not hide durable accepted work from its legitimate host.
    assert_eq!(
        f.runtime()
            .observe(f.child.execution_id())
            .await
            .unwrap()
            .task
            .id,
        f.child.execution_id().to_string()
    );
}
#[tokio::test]
async fn registry_retirement_does_not_certify_an_uncertain_result_or_release_capacity() {
    let f = Fixture::new(true).await;
    let runtime = f.runtime();
    qualify_registry_fixture(&f, 1, runtime.binding_digest().into()).await;
    f.accept(&runtime).await;
    Box::pin(runtime.resume(f.child.execution_id()))
        .await
        .unwrap();
    retire_registry_fixture(&f).await;
    let observed = Box::pin(f.runtime().resume(f.child.execution_id()))
        .await
        .unwrap();
    assert_eq!(observed.task.status.state, TaskState::Working);
    assert!(matches!(
        observed.execution.unwrap().status,
        GovernedProviderStatus::ReconciliationRequired { .. }
    ));
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 1);
    assert!(
        f.coordinator
            .snapshot()
            .await
            .unwrap()
            .roots
            .values()
            .all(|r| r.active_attempts == 1 && r.spent_units == 1)
    );
}
#[tokio::test]
async fn registry_retirement_during_an_in_flight_call_preserves_its_known_completion() {
    let f = Fixture::new(false).await;
    let runtime = f.runtime();
    qualify_registry_fixture(&f, 1, runtime.binding_digest().into()).await;
    f.accept(&runtime).await;
    f.counter.blocking.store(true, Ordering::SeqCst);
    let id = f.child.execution_id();
    let running = tokio::spawn(async move { Box::pin(runtime.resume(id)).await });
    f.counter.entered.notified().await;
    retire_registry_fixture(&f).await;
    f.counter.release.add_permits(1);
    assert_eq!(
        running.await.unwrap().unwrap().task.status.state,
        TaskState::Completed
    );
    assert_eq!(
        f.runtime().observe(id).await.unwrap().task.artifacts.len(),
        1
    );
    assert_eq!(f.counter.calls.load(Ordering::SeqCst), 1);
}
#[tokio::test]
async fn protocol_ten_and_eleven_upgrades_preserve_funded_contexts_and_execution_receipts() {
    for (ambiguous, source_version) in [(false, 10), (false, 11), (true, 10), (true, 11)] {
        let f = Fixture::new(ambiguous).await;
        let runtime = f.runtime();
        if source_version == 11 {
            qualify_registry_fixture(&f, 1, runtime.binding_digest().into()).await;
        }
        f.accept(&runtime).await;
        Box::pin(runtime.resume(f.child.execution_id()))
            .await
            .unwrap();
        let before = f.coordinator.snapshot().await.unwrap();
        let key = StateKey::new(
            "city",
            "tenant",
            KeyKind::Custom(acteon_governance::COORDINATOR_KIND.into()),
            "authority",
        );
        let mut raw = serde_json::to_value(&before).unwrap();
        raw["schema_version"] = source_version.into();
        if source_version == 10 {
            raw.as_object_mut().unwrap().remove("agent_registry");
        }
        raw.as_object_mut().unwrap().remove("federation_trusts");
        raw.as_object_mut().unwrap().remove("federation_imports");
        f.state
            .set(&key, &serde_json::to_string(&raw).unwrap(), None)
            .await
            .unwrap();
        let plan = AuthorityCoordinator::plan_scope_upgrade(
            f.state.clone(),
            "city",
            "tenant",
            acteon_governance::ScopePurpose::Execution,
            "operator",
            "registry protocol upgrade",
        )
        .await
        .unwrap();
        assert_eq!(plan.report().from_protocol, source_version);
        assert_eq!(plan.report().to_protocol, 13);
        plan.apply(&plan.report().review_digest).await.unwrap();
        let after = f.coordinator.snapshot().await.unwrap();
        assert_eq!(before.incarnation, after.incarnation);
        assert_eq!(before.budget_parents, after.budget_parents);
        assert_eq!(before.agent_registry, after.agent_registry);
        for (id, root) in &before.roots {
            assert_eq!(root.active_attempts, after.roots[id].active_attempts);
            assert_eq!(root.spent_units, after.roots[id].spent_units);
            assert_eq!(root.accepted_context, after.roots[id].accepted_context);
        }
        let observed = Box::pin(f.runtime().resume(f.child.execution_id()))
            .await
            .unwrap();
        assert_eq!(
            observed.task.status.state,
            if ambiguous {
                TaskState::Working
            } else {
                TaskState::Completed
            }
        );
        assert_eq!(f.counter.calls.load(Ordering::SeqCst), 1);
    }
}
