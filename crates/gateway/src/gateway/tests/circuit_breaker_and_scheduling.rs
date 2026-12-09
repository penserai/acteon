use super::*;

#[tokio::test]
async fn circuit_breaker_multiple_providers_independent() {
    let store = Arc::new(MemoryStateStore::new());
    let lock = Arc::new(MemoryDistributedLock::new());

    let config = CircuitBreakerConfig {
        failure_threshold: 1,
        success_threshold: 1,
        recovery_timeout: Duration::from_secs(3600),
        fallback_provider: None,
    };

    // email always fails, sms-fallback always succeeds.
    let gw = GatewayBuilder::new()
        .state(store)
        .lock(lock)
        .rules(vec![])
        .provider(Arc::new(FailingMockProvider::new("email")))
        .provider(Arc::new(MockProvider::new("sms-fallback")))
        .executor_config(ExecutorConfig {
            max_retries: 0,
            execution_timeout: Duration::from_secs(5),
            max_concurrent: 10,
            ..ExecutorConfig::default()
        })
        .circuit_breaker(config)
        .build()
        .expect("gateway should build");

    // Trip the email circuit.
    let mut action = test_action();
    let outcome = gw.dispatch(action.clone(), None).await.unwrap();
    assert!(matches!(outcome, ActionOutcome::Failed(_)));

    // Email circuit is open.
    let registry = gw.circuit_breakers().expect("should have registry");
    assert_eq!(
        registry.get("email").unwrap().state().await,
        CircuitState::Open
    );

    // sms-fallback circuit should still be closed.
    assert_eq!(
        registry.get("sms-fallback").unwrap().state().await,
        CircuitState::Closed
    );

    // Dispatch to sms-fallback should succeed.
    action.provider = "sms-fallback".into();
    let outcome2 = gw.dispatch(action, None).await.unwrap();
    assert!(matches!(outcome2, ActionOutcome::Executed(_)));

    // sms-fallback circuit still closed.
    assert_eq!(
        registry.get("sms-fallback").unwrap().state().await,
        CircuitState::Closed
    );
}

#[tokio::test]
async fn circuit_breaker_multi_level_fallback() {
    // A→B→C: A and B are open, C is healthy. Should reroute to C.
    let store = Arc::new(MemoryStateStore::new());
    let lock = Arc::new(MemoryDistributedLock::new());

    let gw = GatewayBuilder::new()
        .state(store)
        .lock(lock)
        .rules(vec![])
        .provider(Arc::new(FailingMockProvider::new("provider-a")))
        .provider(Arc::new(FailingMockProvider::new("provider-b")))
        .provider(Arc::new(MockProvider::new("provider-c")))
        .executor_config(ExecutorConfig {
            max_retries: 0,
            execution_timeout: Duration::from_secs(5),
            max_concurrent: 10,
            ..ExecutorConfig::default()
        })
        .circuit_breaker_provider(
            "provider-a",
            CircuitBreakerConfig {
                failure_threshold: 1,
                success_threshold: 1,
                recovery_timeout: Duration::from_secs(3600),
                fallback_provider: Some("provider-b".into()),
            },
        )
        .circuit_breaker_provider(
            "provider-b",
            CircuitBreakerConfig {
                failure_threshold: 1,
                success_threshold: 1,
                recovery_timeout: Duration::from_secs(3600),
                fallback_provider: Some("provider-c".into()),
            },
        )
        .build()
        .expect("gateway should build");

    // Trip A's circuit.
    let mut action = test_action();
    action.provider = "provider-a".into();
    let outcome = gw.dispatch(action.clone(), None).await.unwrap();
    assert!(matches!(outcome, ActionOutcome::Failed(_)));

    // Trip B's circuit.
    action.provider = "provider-b".into();
    let outcome = gw.dispatch(action.clone(), None).await.unwrap();
    assert!(matches!(outcome, ActionOutcome::Failed(_)));

    // Now dispatch to A. A is open, B is open, C is healthy → reroute to C.
    action.provider = "provider-a".into();
    let outcome = gw.dispatch(action, None).await.unwrap();
    match outcome {
        ActionOutcome::Rerouted {
            original_provider,
            new_provider,
            ..
        } => {
            assert_eq!(original_provider, "provider-a");
            assert_eq!(new_provider, "provider-c");
        }
        other => panic!("expected Rerouted to provider-c, got {other:?}"),
    }
}

#[tokio::test]
async fn circuit_breaker_full_chain_exhausted() {
    // A→B→C: all three are open. Should return CircuitOpen with full chain.
    let store = Arc::new(MemoryStateStore::new());
    let lock = Arc::new(MemoryDistributedLock::new());

    let gw = GatewayBuilder::new()
        .state(store)
        .lock(lock)
        .rules(vec![])
        .provider(Arc::new(FailingMockProvider::new("provider-a")))
        .provider(Arc::new(FailingMockProvider::new("provider-b")))
        .provider(Arc::new(FailingMockProvider::new("provider-c")))
        .executor_config(ExecutorConfig {
            max_retries: 0,
            execution_timeout: Duration::from_secs(5),
            max_concurrent: 10,
            ..ExecutorConfig::default()
        })
        .circuit_breaker_provider(
            "provider-a",
            CircuitBreakerConfig {
                failure_threshold: 1,
                success_threshold: 1,
                recovery_timeout: Duration::from_secs(3600),
                fallback_provider: Some("provider-b".into()),
            },
        )
        .circuit_breaker_provider(
            "provider-b",
            CircuitBreakerConfig {
                failure_threshold: 1,
                success_threshold: 1,
                recovery_timeout: Duration::from_secs(3600),
                fallback_provider: Some("provider-c".into()),
            },
        )
        .circuit_breaker_provider(
            "provider-c",
            CircuitBreakerConfig {
                failure_threshold: 1,
                success_threshold: 1,
                recovery_timeout: Duration::from_secs(3600),
                fallback_provider: None,
            },
        )
        .build()
        .expect("gateway should build");

    // Trip all three circuits.
    let mut action = test_action();
    for name in ["provider-a", "provider-b", "provider-c"] {
        action.provider = name.into();
        let outcome = gw.dispatch(action.clone(), None).await.unwrap();
        assert!(matches!(outcome, ActionOutcome::Failed(_)));
    }

    // Dispatch to A. Entire chain is open → CircuitOpen.
    action.provider = "provider-a".into();
    let outcome = gw.dispatch(action, None).await.unwrap();
    match outcome {
        ActionOutcome::CircuitOpen {
            provider,
            fallback_chain,
        } => {
            assert_eq!(provider, "provider-a");
            assert_eq!(fallback_chain, vec!["provider-b", "provider-c"]);
        }
        other => panic!("expected CircuitOpen with full chain, got {other:?}"),
    }
}

#[tokio::test]
async fn circuit_breaker_long_fallback_chain() {
    // A→B→C→D: A, B, C open; D healthy. Should reroute to D.
    let store = Arc::new(MemoryStateStore::new());
    let lock = Arc::new(MemoryDistributedLock::new());

    let gw = GatewayBuilder::new()
        .state(store)
        .lock(lock)
        .rules(vec![])
        .provider(Arc::new(FailingMockProvider::new("region-us")))
        .provider(Arc::new(FailingMockProvider::new("region-eu")))
        .provider(Arc::new(FailingMockProvider::new("region-ap")))
        .provider(Arc::new(MockProvider::new("region-backup")))
        .executor_config(ExecutorConfig {
            max_retries: 0,
            execution_timeout: Duration::from_secs(5),
            max_concurrent: 10,
            ..ExecutorConfig::default()
        })
        .circuit_breaker_provider(
            "region-us",
            CircuitBreakerConfig {
                failure_threshold: 1,
                success_threshold: 1,
                recovery_timeout: Duration::from_secs(3600),
                fallback_provider: Some("region-eu".into()),
            },
        )
        .circuit_breaker_provider(
            "region-eu",
            CircuitBreakerConfig {
                failure_threshold: 1,
                success_threshold: 1,
                recovery_timeout: Duration::from_secs(3600),
                fallback_provider: Some("region-ap".into()),
            },
        )
        .circuit_breaker_provider(
            "region-ap",
            CircuitBreakerConfig {
                failure_threshold: 1,
                success_threshold: 1,
                recovery_timeout: Duration::from_secs(3600),
                fallback_provider: Some("region-backup".into()),
            },
        )
        .build()
        .expect("gateway should build");

    // Trip first three circuits.
    let mut action = test_action();
    for name in ["region-us", "region-eu", "region-ap"] {
        action.provider = name.into();
        let outcome = gw.dispatch(action.clone(), None).await.unwrap();
        assert!(matches!(outcome, ActionOutcome::Failed(_)));
    }

    // Dispatch to region-us → should cascade to region-backup.
    action.provider = "region-us".into();
    let outcome = gw.dispatch(action, None).await.unwrap();
    match outcome {
        ActionOutcome::Rerouted {
            original_provider,
            new_provider,
            ..
        } => {
            assert_eq!(original_provider, "region-us");
            assert_eq!(new_provider, "region-backup");
        }
        other => panic!("expected Rerouted to region-backup, got {other:?}"),
    }
}

#[tokio::test]
async fn dispatch_emits_stream_event_on_allow() {
    let gw = build_gateway(vec![]);
    let mut rx = gw.stream_tx().subscribe();

    let outcome = gw.dispatch(test_action(), None).await.unwrap();
    assert!(matches!(outcome, ActionOutcome::Executed(_)));

    let event = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .expect("should receive within timeout")
        .expect("broadcast should not be closed");

    assert_eq!(event.namespace, "notifications");
    assert_eq!(event.tenant, "tenant-1");
    assert_eq!(event.action_type.as_deref(), Some("send_email"));
    assert!(event.action_id.is_some());
    match event.event_type {
        StreamEventType::ActionDispatched { outcome, provider } => {
            assert_eq!(provider, "email");
            assert!(matches!(outcome, ActionOutcome::Executed(_)));
        }
        other => panic!("expected ActionDispatched, got {other:?}"),
    }
}

#[tokio::test]
async fn dispatch_emits_stream_event_on_suppress() {
    let rules = vec![Rule::new(
        "block-all",
        Expr::Bool(true),
        RuleAction::Suppress,
    )];
    let gw = build_gateway(rules);
    let mut rx = gw.stream_tx().subscribe();

    let outcome = gw.dispatch(test_action(), None).await.unwrap();
    assert!(matches!(outcome, ActionOutcome::Suppressed { .. }));

    let event = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .expect("should receive within timeout")
        .expect("broadcast should not be closed");

    match event.event_type {
        StreamEventType::ActionDispatched { outcome, .. } => {
            assert!(matches!(outcome, ActionOutcome::Suppressed { .. }));
        }
        other => panic!("expected ActionDispatched, got {other:?}"),
    }
}

#[tokio::test]
async fn dispatch_emits_stream_event_on_reroute() {
    let rules = vec![Rule::new(
        "reroute-sms",
        Expr::Bool(true),
        RuleAction::Reroute {
            target_provider: "sms-fallback".into(),
        },
    )];
    let gw = build_gateway(rules);
    let mut rx = gw.stream_tx().subscribe();

    let outcome = gw.dispatch(test_action(), None).await.unwrap();
    assert!(matches!(outcome, ActionOutcome::Rerouted { .. }));

    let event = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .expect("should receive within timeout")
        .expect("broadcast should not be closed");

    match event.event_type {
        StreamEventType::ActionDispatched { outcome, .. } => {
            assert!(matches!(outcome, ActionOutcome::Rerouted { .. }));
        }
        other => panic!("expected ActionDispatched, got {other:?}"),
    }
}

#[tokio::test]
async fn dispatch_emits_stream_event_on_throttle() {
    let rules = vec![Rule::new(
        "rate-limit",
        Expr::Bool(true),
        RuleAction::Throttle {
            max_count: 0,
            window_seconds: 60,
        },
    )];
    let gw = build_gateway(rules);
    let mut rx = gw.stream_tx().subscribe();

    let outcome = gw.dispatch(test_action(), None).await.unwrap();
    assert!(matches!(outcome, ActionOutcome::Throttled { .. }));

    let event = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .expect("should receive within timeout")
        .expect("broadcast should not be closed");

    match event.event_type {
        StreamEventType::ActionDispatched { outcome, .. } => {
            assert!(matches!(outcome, ActionOutcome::Throttled { .. }));
        }
        other => panic!("expected ActionDispatched, got {other:?}"),
    }
}

// -- Scheduled action tests ------------------------------------------------

#[tokio::test]
async fn dispatch_schedule_returns_scheduled_outcome() {
    let rules = vec![Rule::new(
        "delay-send",
        Expr::Bool(true),
        RuleAction::Schedule { delay_seconds: 60 },
    )];
    let gw = build_gateway(rules);
    let outcome = gw.dispatch(test_action(), None).await.unwrap();
    match outcome {
        ActionOutcome::Scheduled {
            ref action_id,
            scheduled_for,
        } => {
            assert!(!action_id.is_empty(), "action_id should not be empty");
            // scheduled_for should be roughly 60 seconds in the future
            let now = chrono::Utc::now();
            let diff = (scheduled_for - now).num_seconds();
            assert!(
                (55..=65).contains(&diff),
                "scheduled_for should be ~60s in the future, got {diff}s"
            );
        }
        other => panic!("expected Scheduled, got {other:?}"),
    }

    let snap = gw.metrics().snapshot();
    assert_eq!(snap.dispatched, 1);
    assert_eq!(snap.scheduled, 1);
    assert_eq!(snap.executed, 0);
}

#[tokio::test]
async fn dispatch_schedule_stores_state() {
    let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let lock: Arc<dyn DistributedLock> = Arc::new(MemoryDistributedLock::new());

    let rules = vec![Rule::new(
        "delay-send",
        Expr::Bool(true),
        RuleAction::Schedule { delay_seconds: 120 },
    )];

    let gw = GatewayBuilder::new()
        .state(Arc::clone(&store))
        .lock(lock)
        .rules(rules)
        .provider(Arc::new(MockProvider::new("email")))
        .executor_config(ExecutorConfig {
            max_retries: 0,
            execution_timeout: Duration::from_secs(5),
            max_concurrent: 10,
            ..ExecutorConfig::default()
        })
        .build()
        .expect("gateway should build");

    let action = test_action();
    let outcome = gw.dispatch(action.clone(), None).await.unwrap();

    let action_id = match &outcome {
        ActionOutcome::Scheduled { action_id, .. } => action_id.clone(),
        other => panic!("expected Scheduled, got {other:?}"),
    };

    // Verify the scheduled action data was stored
    let sched_key = acteon_state::StateKey::new(
        "notifications",
        "tenant-1",
        acteon_state::KeyKind::ScheduledAction,
        &action_id,
    );
    let data = store.get(&sched_key).await.unwrap();
    assert!(
        data.is_some(),
        "scheduled action data should exist in state store"
    );

    let parsed: serde_json::Value = serde_json::from_str(&data.unwrap()).unwrap();
    assert_eq!(parsed["action_id"].as_str().unwrap(), action_id);
    assert!(parsed["action"].is_object());
    assert!(parsed["scheduled_for"].is_string());
    assert!(parsed["created_at"].is_string());

    // Verify the pending scheduled index was stored
    let pending_key = acteon_state::StateKey::new(
        "notifications",
        "tenant-1",
        acteon_state::KeyKind::PendingScheduled,
        &action_id,
    );
    let pending_data = store.get(&pending_key).await.unwrap();
    assert!(
        pending_data.is_some(),
        "pending scheduled index should exist"
    );
}

#[tokio::test]
async fn dispatch_schedule_zero_delay_errors() {
    let rules = vec![Rule::new(
        "bad-delay",
        Expr::Bool(true),
        RuleAction::Schedule { delay_seconds: 0 },
    )];
    let gw = build_gateway(rules);
    let result = gw.dispatch(test_action(), None).await;
    assert!(result.is_err(), "zero delay should produce an error");
    let err_msg = result.unwrap_err().to_string();
    assert!(
        err_msg.contains("at least 1 second"),
        "error should mention minimum delay: {err_msg}"
    );
}

#[tokio::test]
async fn dispatch_schedule_exceeds_max_delay_errors() {
    // 8 days > 7 days max
    let rules = vec![Rule::new(
        "too-long",
        Expr::Bool(true),
        RuleAction::Schedule {
            delay_seconds: 8 * 24 * 60 * 60,
        },
    )];
    let gw = build_gateway(rules);
    let result = gw.dispatch(test_action(), None).await;
    assert!(
        result.is_err(),
        "exceeding max delay should produce an error"
    );
    let err_msg = result.unwrap_err().to_string();
    assert!(
        err_msg.contains("exceeds maximum"),
        "error should mention maximum: {err_msg}"
    );
}

#[tokio::test]
async fn dispatch_schedule_max_boundary_succeeds() {
    // Exactly 7 days should succeed
    let rules = vec![Rule::new(
        "max-delay",
        Expr::Bool(true),
        RuleAction::Schedule {
            delay_seconds: 7 * 24 * 60 * 60,
        },
    )];
    let gw = build_gateway(rules);
    let outcome = gw.dispatch(test_action(), None).await.unwrap();
    assert!(
        matches!(outcome, ActionOutcome::Scheduled { .. }),
        "exactly 7 days should succeed"
    );
}

#[tokio::test]
async fn dispatch_schedule_prevents_reschedule() {
    let rules = vec![Rule::new(
        "delay",
        Expr::Bool(true),
        RuleAction::Schedule { delay_seconds: 60 },
    )];
    let gw = build_gateway(rules);

    // Simulate an action that was already dispatched by the scheduler
    let mut action = test_action();
    let payload = action.payload.as_object_mut().unwrap();
    payload.insert(
        "_scheduled_dispatch".to_string(),
        serde_json::Value::Bool(true),
    );

    let result = gw.dispatch(action, None).await;
    assert!(
        result.is_err(),
        "re-scheduling an already-scheduled action should fail"
    );
    let err_msg = result.unwrap_err().to_string();
    assert!(
        err_msg.contains("re-schedule"),
        "error should mention re-schedule: {err_msg}"
    );
}

#[tokio::test]
async fn dispatch_schedule_emits_stream_event() {
    let rules = vec![Rule::new(
        "delay-send",
        Expr::Bool(true),
        RuleAction::Schedule { delay_seconds: 30 },
    )];
    let gw = build_gateway(rules);
    let mut rx = gw.stream_tx().subscribe();

    let outcome = gw.dispatch(test_action(), None).await.unwrap();
    assert!(matches!(outcome, ActionOutcome::Scheduled { .. }));

    let event = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .expect("should receive within timeout")
        .expect("broadcast should not be closed");

    match event.event_type {
        acteon_core::StreamEventType::ActionDispatched { outcome, .. } => {
            assert!(matches!(outcome, ActionOutcome::Scheduled { .. }));
        }
        other => panic!("expected ActionDispatched, got {other:?}"),
    }
}

#[tokio::test]
async fn dispatch_schedule_unique_action_ids() {
    let rules = vec![Rule::new(
        "delay",
        Expr::Bool(true),
        RuleAction::Schedule { delay_seconds: 60 },
    )];
    let gw = build_gateway(rules);

    let mut ids = Vec::new();
    for _ in 0..10 {
        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        if let ActionOutcome::Scheduled { action_id, .. } = outcome {
            ids.push(action_id);
        }
    }
    // All IDs should be unique
    let unique: std::collections::HashSet<_> = ids.iter().collect();
    assert_eq!(
        unique.len(),
        10,
        "all scheduled action IDs should be unique"
    );
}

#[tokio::test]
async fn dispatch_schedule_metrics_increment() {
    let rules = vec![Rule::new(
        "delay",
        Expr::Bool(true),
        RuleAction::Schedule { delay_seconds: 10 },
    )];
    let gw = build_gateway(rules);

    for _ in 0..5 {
        let _ = gw.dispatch(test_action(), None).await.unwrap();
    }

    let snap = gw.metrics().snapshot();
    assert_eq!(snap.dispatched, 5);
    assert_eq!(snap.scheduled, 5);
    assert_eq!(snap.executed, 0);
    assert_eq!(snap.suppressed, 0);
}

#[tokio::test]
async fn dry_run_does_not_emit_stream_event() {
    let gw = build_gateway(vec![]);
    let mut rx = gw.stream_tx().subscribe();

    let outcome = gw.dispatch_dry_run(test_action(), None).await.unwrap();
    assert!(matches!(outcome, ActionOutcome::DryRun { .. }));

    // No event should be emitted for dry-run.
    let result = tokio::time::timeout(Duration::from_millis(100), rx.recv()).await;
    assert!(result.is_err(), "dry-run should not emit a stream event");
}

#[tokio::test]
async fn multiple_subscribers_receive_same_event() {
    let gw = build_gateway(vec![]);
    let mut rx1 = gw.stream_tx().subscribe();
    let mut rx2 = gw.stream_tx().subscribe();
    let mut rx3 = gw.stream_tx().subscribe();

    let _ = gw.dispatch(test_action(), None).await.unwrap();

    for (i, rx) in [&mut rx1, &mut rx2, &mut rx3].iter_mut().enumerate() {
        let event = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap_or_else(|_| panic!("subscriber {i} should receive within timeout"))
            .unwrap_or_else(|_| panic!("subscriber {i} should not see closed channel"));
        assert_eq!(event.namespace, "notifications");
    }
}

#[tokio::test]
async fn no_subscriber_does_not_block_dispatch() {
    let gw = build_gateway(vec![]);
    // No subscribers at all -- dispatch should still succeed.
    let outcome = gw.dispatch(test_action(), None).await.unwrap();
    assert!(matches!(outcome, ActionOutcome::Executed(_)));
}

#[tokio::test]
async fn stream_event_id_is_unique_per_dispatch() {
    let gw = build_gateway(vec![]);
    let mut rx = gw.stream_tx().subscribe();

    let _ = gw.dispatch(test_action(), None).await.unwrap();
    let _ = gw.dispatch(test_action(), None).await.unwrap();

    let event1 = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .unwrap()
        .unwrap();
    let event2 = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .unwrap()
        .unwrap();

    assert_ne!(
        event1.id, event2.id,
        "each stream event should have a unique id"
    );
}

#[tokio::test]
async fn stream_event_carries_correct_action_metadata() {
    let gw = build_gateway(vec![]);
    let mut rx = gw.stream_tx().subscribe();

    let action = Action::new(
        "payments",
        "tenant-42",
        "email",
        "process_payment",
        serde_json::json!({"amount": 100}),
    );
    let action_id = action.id.to_string();

    let _ = gw.dispatch(action, None).await.unwrap();

    let event = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .unwrap()
        .unwrap();

    assert_eq!(event.namespace, "payments");
    assert_eq!(event.tenant, "tenant-42");
    assert_eq!(event.action_type.as_deref(), Some("process_payment"));
    assert_eq!(event.action_id.as_deref(), Some(action_id.as_str()));
}

#[tokio::test]
async fn broadcast_lagged_subscriber_gets_error() {
    // Build a gateway with a very small buffer.
    let store = Arc::new(MemoryStateStore::new());
    let lock = Arc::new(MemoryDistributedLock::new());
    let gw = GatewayBuilder::new()
        .state(store)
        .lock(lock)
        .provider(Arc::new(MockProvider::new("email")))
        .executor_config(ExecutorConfig {
            max_retries: 0,
            execution_timeout: Duration::from_secs(5),
            max_concurrent: 10,
            ..ExecutorConfig::default()
        })
        .stream_buffer_size(2)
        .build()
        .expect("gateway should build");

    let mut rx = gw.stream_tx().subscribe();

    // Dispatch more events than the buffer can hold.
    for _ in 0..5 {
        let _ = gw.dispatch(test_action(), None).await.unwrap();
    }

    // The slow subscriber should see a Lagged error.
    let mut saw_lagged = false;
    for _ in 0..5 {
        match rx.try_recv() {
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {
                saw_lagged = true;
                break;
            }
            Ok(_) => continue,
            Err(tokio::sync::broadcast::error::TryRecvError::Empty) => break,
            Err(tokio::sync::broadcast::error::TryRecvError::Closed) => break,
        }
    }
    assert!(saw_lagged, "slow subscriber should experience lagged error");
}

#[tokio::test]
async fn caller_payload_markers_cannot_bypass_quota() {
    let policy = make_quota_policy(
        "notifications",
        "tenant-1",
        1,
        acteon_core::QuotaWindow::Hourly,
        acteon_core::OverageBehavior::Block,
        true,
    );
    let gw = build_gateway_with_quota(vec![policy]);
    assert!(matches!(
        gw.dispatch(test_action(), None).await.unwrap(),
        ActionOutcome::Executed(_)
    ));
    for marker in [
        "_scheduled_dispatch",
        "_recurring_dispatch",
        "_group_dispatch",
    ] {
        let mut action = test_action();
        action.payload = serde_json::json!({marker: true});
        assert!(
            matches!(
                gw.dispatch(action, None).await.unwrap(),
                ActionOutcome::QuotaExceeded { .. }
            ),
            "accepted {marker}"
        );
    }
    assert!(matches!(
        gw.dispatch_precounted_action(test_action()).await.unwrap(),
        ActionOutcome::Executed(_)
    ));
}

#[tokio::test]
async fn quota_blocks_when_exceeded() {
    let policy = make_quota_policy(
        "notifications",
        "tenant-1",
        3,
        acteon_core::QuotaWindow::Hourly,
        acteon_core::OverageBehavior::Block,
        true,
    );
    let gw = build_gateway_with_quota(vec![policy]);

    // First 3 dispatches should succeed.
    for i in 0..3 {
        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(
            matches!(outcome, ActionOutcome::Executed(_)),
            "dispatch {i} should succeed within quota"
        );
    }

    // 4th dispatch should be blocked.
    let outcome = gw.dispatch(test_action(), None).await.unwrap();
    match outcome {
        ActionOutcome::QuotaExceeded {
            tenant,
            limit,
            used,
            overage_behavior,
        } => {
            assert_eq!(tenant, "tenant-1");
            assert_eq!(limit, 3);
            assert_eq!(used, 4, "post-increment value after atomic increment");
            assert_eq!(overage_behavior, "block");
        }
        other => panic!("expected QuotaExceeded, got {other:?}"),
    }

    let snap = gw.metrics().snapshot();
    assert_eq!(snap.executed, 3);
    assert_eq!(snap.quota_exceeded, 1);
}
