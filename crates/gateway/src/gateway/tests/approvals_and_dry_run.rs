use super::*;

#[tokio::test]
async fn approval_notification_failure_retry_succeeds() {
    let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let lock: Arc<dyn DistributedLock> = Arc::new(MemoryDistributedLock::new());

    // Gateway A: FailingMockProvider("slack") — notification will fail.
    let gw_a = build_approval_gateway_with_state(
        vec![approval_rule(3600)],
        vec![
            Arc::new(MockProvider::new("payments")),
            Arc::new(FailingMockProvider::new("slack")),
        ],
        Arc::clone(&store),
        Arc::clone(&lock),
    );

    let outcome = gw_a.dispatch(refund_action(), None).await.unwrap();
    let approval_id = match outcome {
        ActionOutcome::PendingApproval {
            approval_id,
            notification_sent,
            ..
        } => {
            assert!(
                !notification_sent,
                "notification should fail with FailingMockProvider"
            );
            approval_id
        }
        other => panic!("expected PendingApproval, got {other:?}"),
    };

    // Gateway B: shares same state, has a working MockProvider("slack").
    let gw_b = build_approval_gateway_with_state(
        vec![approval_rule(3600)],
        vec![
            Arc::new(MockProvider::new("payments")),
            Arc::new(MockProvider::new("slack")),
        ],
        Arc::clone(&store),
        Arc::clone(&lock),
    );

    let retried = gw_b
        .retry_approval_notification("payments", "tenant-1", &approval_id)
        .await
        .unwrap();
    assert!(retried, "retry should succeed with working provider");

    // Calling retry again should return false (already sent).
    let retried_again = gw_b
        .retry_approval_notification("payments", "tenant-1", &approval_id)
        .await
        .unwrap();
    assert!(
        !retried_again,
        "second retry should return false (notification already sent)"
    );
}

#[tokio::test]
async fn approval_expired_link_returns_error() {
    let gw = build_approval_gateway(
        vec![approval_rule(2)],
        vec![
            Arc::new(MockProvider::new("payments")),
            Arc::new(MockProvider::new("slack")),
        ],
    );

    let outcome = gw.dispatch(refund_action(), None).await.unwrap();
    let (approval_id, approve_url) = match outcome {
        ActionOutcome::PendingApproval {
            approval_id,
            approve_url,
            ..
        } => (approval_id, approve_url),
        other => panic!("expected PendingApproval, got {other:?}"),
    };

    let sig = parse_query_param(&approve_url, "sig").expect("sig param");
    let expires_at: i64 = parse_query_param(&approve_url, "expires_at")
        .expect("expires_at param")
        .parse()
        .expect("expires_at should be an integer");
    let kid = parse_query_param(&approve_url, "kid");

    // Wait for the approval to expire (2-second timeout + buffer).
    tokio::time::sleep(Duration::from_secs(3)).await;

    let result = gw
        .execute_approval(
            "payments",
            "tenant-1",
            &approval_id,
            &sig,
            expires_at,
            kid.as_deref(),
        )
        .await;
    assert!(
        result.is_err(),
        "expired approval should return an error, got {result:?}"
    );
}

#[tokio::test]
async fn approval_key_rotation_old_key_still_verifies() {
    use crate::gateway::{ApprovalKey, ApprovalKeySet};

    let old_secret = b"old-secret-key-for-rotation!!!!".to_vec();
    let new_secret = b"new-secret-key-for-rotation!!!!".to_vec();

    let store = Arc::new(MemoryStateStore::new());
    let lock = Arc::new(MemoryDistributedLock::new());

    // Build a gateway with only the old key (simulating the previous deployment).
    let old_keys = ApprovalKeySet::new(vec![ApprovalKey {
        kid: "k1".into(),
        secret: old_secret.clone(),
    }]);

    let gw_old = GatewayBuilder::new()
        .state(Arc::clone(&store) as Arc<dyn StateStore>)
        .lock(Arc::clone(&lock) as Arc<dyn DistributedLock>)
        .rules(vec![approval_rule(3600)])
        .provider(Arc::new(MockProvider::new("payments")))
        .provider(Arc::new(MockProvider::new("slack")))
        .approval_keys(old_keys)
        .external_url("https://test.example.com")
        .build()
        .expect("gateway should build");

    // Dispatch to get a signed URL from the old key.
    let outcome = gw_old.dispatch(refund_action(), None).await.unwrap();
    let (approval_id, approve_url) = match outcome {
        ActionOutcome::PendingApproval {
            approval_id,
            approve_url,
            ..
        } => (approval_id, approve_url),
        other => panic!("expected PendingApproval, got {other:?}"),
    };

    let sig = parse_query_param(&approve_url, "sig").expect("sig param");
    let expires_at: i64 = parse_query_param(&approve_url, "expires_at")
        .expect("expires_at param")
        .parse()
        .expect("expires_at should be an integer");
    let kid = parse_query_param(&approve_url, "kid");
    assert_eq!(kid.as_deref(), Some("k1"), "URL should contain kid=k1");

    // Build a new gateway with rotated keys: k2 is current, k1 is still accepted.
    let rotated_keys = ApprovalKeySet::new(vec![
        ApprovalKey {
            kid: "k2".into(),
            secret: new_secret,
        },
        ApprovalKey {
            kid: "k1".into(),
            secret: old_secret,
        },
    ]);

    let gw_new = GatewayBuilder::new()
        .state(store as Arc<dyn StateStore>)
        .lock(lock as Arc<dyn DistributedLock>)
        .rules(vec![approval_rule(3600)])
        .provider(Arc::new(MockProvider::new("payments")))
        .provider(Arc::new(MockProvider::new("slack")))
        .approval_keys(rotated_keys)
        .external_url("https://test.example.com")
        .build()
        .expect("gateway should build");

    // The old-key-signed URL should still verify on the new gateway.
    let result = gw_new
        .execute_approval(
            "payments",
            "tenant-1",
            &approval_id,
            &sig,
            expires_at,
            kid.as_deref(),
        )
        .await
        .unwrap();
    assert!(
        matches!(result, ActionOutcome::Executed(_)),
        "old-key-signed approval should still execute after rotation, got {result:?}"
    );
}

#[tokio::test]
async fn approval_backward_compat_no_kid_in_url() {
    use crate::gateway::ApprovalKeySet;

    let secret = b"compat-test-secret-key-value!!!".to_vec();
    let store = Arc::new(MemoryStateStore::new());
    let lock = Arc::new(MemoryDistributedLock::new());

    let keys = ApprovalKeySet::from_single(secret);

    let gw = GatewayBuilder::new()
        .state(Arc::clone(&store) as Arc<dyn StateStore>)
        .lock(Arc::clone(&lock) as Arc<dyn DistributedLock>)
        .rules(vec![approval_rule(3600)])
        .provider(Arc::new(MockProvider::new("payments")))
        .provider(Arc::new(MockProvider::new("slack")))
        .approval_keys(keys)
        .external_url("https://test.example.com")
        .build()
        .expect("gateway should build");

    let outcome = gw.dispatch(refund_action(), None).await.unwrap();
    let (approval_id, approve_url) = match outcome {
        ActionOutcome::PendingApproval {
            approval_id,
            approve_url,
            ..
        } => (approval_id, approve_url),
        other => panic!("expected PendingApproval, got {other:?}"),
    };

    let sig = parse_query_param(&approve_url, "sig").expect("sig param");
    let expires_at: i64 = parse_query_param(&approve_url, "expires_at")
        .expect("expires_at param")
        .parse()
        .expect("expires_at should be an integer");

    // Pass kid as None to simulate a legacy URL without kid parameter.
    let result = gw
        .execute_approval("payments", "tenant-1", &approval_id, &sig, expires_at, None)
        .await
        .unwrap();
    assert!(
        matches!(result, ActionOutcome::Executed(_)),
        "verification with kid=None should succeed by trying all keys, got {result:?}"
    );
}

#[tokio::test]
async fn approval_unknown_kid_rejected() {
    let gw = build_approval_gateway(
        vec![approval_rule(3600)],
        vec![
            Arc::new(MockProvider::new("payments")),
            Arc::new(MockProvider::new("slack")),
        ],
    );

    let outcome = gw.dispatch(refund_action(), None).await.unwrap();
    let (approval_id, approve_url) = match outcome {
        ActionOutcome::PendingApproval {
            approval_id,
            approve_url,
            ..
        } => (approval_id, approve_url),
        other => panic!("expected PendingApproval, got {other:?}"),
    };

    let sig = parse_query_param(&approve_url, "sig").expect("sig param");
    let expires_at: i64 = parse_query_param(&approve_url, "expires_at")
        .expect("expires_at param")
        .parse()
        .expect("expires_at should be an integer");

    // Pass an unknown kid -- verification should fail.
    let result = gw
        .execute_approval(
            "payments",
            "tenant-1",
            &approval_id,
            &sig,
            expires_at,
            Some("bad"),
        )
        .await;
    assert!(
        result.is_err(),
        "unknown kid should cause verification failure, got {result:?}"
    );
}

#[test]
fn approval_keyset_from_single() {
    use crate::gateway::ApprovalKeySet;

    let secret = b"my-secret".to_vec();
    let ks = ApprovalKeySet::from_single(secret.clone());

    assert_eq!(ks.current().kid, "k0");
    assert_eq!(ks.current().secret, secret);
    assert_eq!(ks.all().len(), 1);
    assert!(ks.get("k0").is_some());
    assert!(ks.get("k1").is_none());
}

#[tokio::test]
async fn llm_guardrail_blocks_action() {
    let evaluator = Arc::new(acteon_llm::MockLlmEvaluator::denying("unsafe action"));
    let gw = build_gateway_with_llm(vec![], evaluator, true);

    let outcome = gw.dispatch(test_action(), None).await.unwrap();
    assert!(
        matches!(outcome, ActionOutcome::Suppressed { ref rule } if rule.contains("LLM guardrail")),
        "LLM deny should produce Suppressed outcome, got {outcome:?}"
    );

    let snap = gw.metrics().snapshot();
    assert_eq!(snap.llm_guardrail_denied, 1);
    assert_eq!(snap.llm_guardrail_allowed, 0);
}

#[tokio::test]
async fn llm_guardrail_allows_action() {
    let evaluator = Arc::new(acteon_llm::MockLlmEvaluator::allowing());
    let gw = build_gateway_with_llm(vec![], evaluator, true);

    let outcome = gw.dispatch(test_action(), None).await.unwrap();
    assert!(
        matches!(outcome, ActionOutcome::Executed(_)),
        "LLM allow should let action execute, got {outcome:?}"
    );

    let snap = gw.metrics().snapshot();
    assert_eq!(snap.llm_guardrail_allowed, 1);
    assert_eq!(snap.llm_guardrail_denied, 0);
}

#[tokio::test]
async fn llm_guardrail_skips_already_denied() {
    // Use a FailingLlmEvaluator — if the LLM is actually called, it would
    // produce an error. The test verifies the LLM is never consulted for
    // already-denied actions.
    let evaluator = Arc::new(acteon_llm::FailingLlmEvaluator::new("should not be called"));
    let rules = vec![Rule::new("deny-all", Expr::Bool(true), RuleAction::Deny)];
    let gw = build_gateway_with_llm(rules, evaluator, false);

    let outcome = gw.dispatch(test_action(), None).await.unwrap();
    assert!(
        matches!(outcome, ActionOutcome::Suppressed { .. }),
        "already-denied action should stay denied, got {outcome:?}"
    );

    let snap = gw.metrics().snapshot();
    assert_eq!(
        snap.llm_guardrail_errors, 0,
        "LLM should not have been called"
    );
    assert_eq!(snap.llm_guardrail_allowed, 0);
    assert_eq!(snap.llm_guardrail_denied, 0);
}

#[tokio::test]
async fn llm_guardrail_fail_open() {
    let evaluator = Arc::new(acteon_llm::FailingLlmEvaluator::new("service unavailable"));
    let gw = build_gateway_with_llm(vec![], evaluator, true);

    let outcome = gw.dispatch(test_action(), None).await.unwrap();
    assert!(
        matches!(outcome, ActionOutcome::Executed(_)),
        "fail-open should allow action on LLM error, got {outcome:?}"
    );

    let snap = gw.metrics().snapshot();
    assert_eq!(snap.llm_guardrail_errors, 1);
}

#[tokio::test]
async fn llm_guardrail_fail_closed() {
    let evaluator = Arc::new(acteon_llm::FailingLlmEvaluator::new("service unavailable"));
    let gw = build_gateway_with_llm(vec![], evaluator, false);

    let outcome = gw.dispatch(test_action(), None).await.unwrap();
    assert!(
        matches!(outcome, ActionOutcome::Suppressed { ref rule } if rule.contains("LLM guardrail")),
        "fail-closed should deny action on LLM error, got {outcome:?}"
    );

    let snap = gw.metrics().snapshot();
    assert_eq!(snap.llm_guardrail_errors, 1);
}

// -- LLM policy resolution tests ------------------------------------------

#[tokio::test]
async fn llm_guardrail_uses_rule_metadata_policy() {
    let evaluator = Arc::new(acteon_llm::CapturingLlmEvaluator::new());
    let mut meta = HashMap::new();
    meta.insert("llm_policy".into(), "Block DROP statements".into());

    let rules =
        vec![Rule::new("guard-sql", Expr::Bool(true), RuleAction::Allow).with_metadata(meta)];

    let gw = build_gateway_with_llm_policies(rules, evaluator.clone(), true, HashMap::new());

    let _ = gw.dispatch(test_action(), None).await.unwrap();
    let policies = evaluator.captured_policies();
    assert_eq!(policies.len(), 1);
    assert_eq!(policies[0], "Block DROP statements");
}

#[tokio::test]
async fn llm_guardrail_uses_action_type_policy() {
    let evaluator = Arc::new(acteon_llm::CapturingLlmEvaluator::new());
    let mut action_policies = HashMap::new();
    action_policies.insert("send_email".into(), "Block spam content".into());

    // No rules with metadata — should fall through to action-type map.
    let gw = build_gateway_with_llm_policies(vec![], evaluator.clone(), true, action_policies);

    let _ = gw.dispatch(test_action(), None).await.unwrap();
    let policies = evaluator.captured_policies();
    assert_eq!(policies.len(), 1);
    assert_eq!(policies[0], "Block spam content");
}

#[tokio::test]
async fn llm_guardrail_falls_back_to_global() {
    let evaluator = Arc::new(acteon_llm::CapturingLlmEvaluator::new());

    // No rule metadata, no action-type map — should use global "test policy".
    let gw = build_gateway_with_llm_policies(vec![], evaluator.clone(), true, HashMap::new());

    let _ = gw.dispatch(test_action(), None).await.unwrap();
    let policies = evaluator.captured_policies();
    assert_eq!(policies.len(), 1);
    assert_eq!(policies[0], "test policy");
}

#[tokio::test]
async fn llm_guardrail_rule_metadata_overrides_action_type() {
    let evaluator = Arc::new(acteon_llm::CapturingLlmEvaluator::new());

    let mut meta = HashMap::new();
    meta.insert("llm_policy".into(), "Rule-level policy".into());
    let rules =
        vec![Rule::new("guard-email", Expr::Bool(true), RuleAction::Allow).with_metadata(meta)];

    let mut action_policies = HashMap::new();
    action_policies.insert("send_email".into(), "Action-type policy".into());

    let gw = build_gateway_with_llm_policies(rules, evaluator.clone(), true, action_policies);

    let _ = gw.dispatch(test_action(), None).await.unwrap();
    let policies = evaluator.captured_policies();
    assert_eq!(policies.len(), 1);
    // Rule metadata should win over action-type policy.
    assert_eq!(policies[0], "Rule-level policy");
}

// -- Dry-run tests --------------------------------------------------------

#[tokio::test]
async fn dry_run_allow_no_rules() {
    let gw = build_gateway(vec![]);
    let outcome = gw.dispatch_dry_run(test_action(), None).await.unwrap();
    match outcome {
        ActionOutcome::DryRun {
            verdict,
            matched_rule,
            would_be_provider,
        } => {
            assert_eq!(verdict, "allow");
            assert!(matched_rule.is_none());
            assert_eq!(would_be_provider, "email");
        }
        other => panic!("expected DryRun, got {other:?}"),
    }
}

#[tokio::test]
async fn dry_run_suppress() {
    let rules = vec![Rule::new(
        "block-all",
        Expr::Bool(true),
        RuleAction::Suppress,
    )];
    let gw = build_gateway(rules);
    let outcome = gw.dispatch_dry_run(test_action(), None).await.unwrap();
    match outcome {
        ActionOutcome::DryRun {
            verdict,
            matched_rule,
            would_be_provider,
        } => {
            assert_eq!(verdict, "suppress");
            assert_eq!(matched_rule.as_deref(), Some("block-all"));
            assert_eq!(would_be_provider, "email");
        }
        other => panic!("expected DryRun, got {other:?}"),
    }
}

#[tokio::test]
async fn dry_run_reroute() {
    let rules = vec![Rule::new(
        "reroute-sms",
        Expr::Bool(true),
        RuleAction::Reroute {
            target_provider: "sms-fallback".into(),
        },
    )];
    let gw = build_gateway(rules);
    let outcome = gw.dispatch_dry_run(test_action(), None).await.unwrap();
    match outcome {
        ActionOutcome::DryRun {
            verdict,
            matched_rule,
            would_be_provider,
        } => {
            assert_eq!(verdict, "reroute");
            assert_eq!(matched_rule.as_deref(), Some("reroute-sms"));
            assert_eq!(would_be_provider, "sms-fallback");
        }
        other => panic!("expected DryRun, got {other:?}"),
    }
}

#[tokio::test]
async fn dry_run_does_not_execute_provider() {
    let (gw, captured) = build_capturing_gateway(vec![]);
    let outcome = gw.dispatch_dry_run(test_action(), None).await.unwrap();
    assert!(matches!(outcome, ActionOutcome::DryRun { .. }));
    // Provider should NOT have been called.
    assert!(captured.lock().unwrap().is_empty());
}

#[tokio::test]
async fn dry_run_does_not_record_dedup_key() {
    let rules = vec![Rule::new(
        "dedup",
        Expr::Bool(true),
        RuleAction::Deduplicate {
            ttl_seconds: Some(300),
        },
    )];
    let gw = build_gateway(rules);

    let mut action = test_action();
    action.dedup_key = Some("unique-key".into());

    // Dry-run should return the verdict without recording the dedup key.
    let dry_outcome = gw.dispatch_dry_run(action.clone(), None).await.unwrap();
    match &dry_outcome {
        ActionOutcome::DryRun { verdict, .. } => assert_eq!(verdict, "deduplicate"),
        other => panic!("expected DryRun, got {other:?}"),
    }

    // Normal dispatch should still execute (key was NOT recorded by dry-run).
    let normal_outcome = gw.dispatch(action.clone(), None).await.unwrap();
    assert!(
        matches!(normal_outcome, ActionOutcome::Executed(_)),
        "first normal dispatch should execute because dry-run did not record dedup key"
    );
}

#[tokio::test]
async fn dry_run_batch() {
    let rules = vec![Rule::new(
        "block-all",
        Expr::Bool(true),
        RuleAction::Suppress,
    )];
    let gw = build_gateway(rules);

    let actions = vec![test_action(), test_action()];
    let results = gw.dispatch_batch_dry_run(actions, None).await;
    assert_eq!(results.len(), 2);
    for result in results {
        let outcome = result.unwrap();
        assert!(matches!(outcome, ActionOutcome::DryRun { .. }));
    }
}

#[tokio::test]
async fn dry_run_throttle() {
    let rules = vec![Rule::new(
        "rate-limit",
        Expr::Bool(true),
        RuleAction::Throttle {
            max_count: 100,
            window_seconds: 60,
        },
    )];
    let gw = build_gateway(rules);

    let outcome = gw.dispatch_dry_run(test_action(), None).await.unwrap();
    match outcome {
        ActionOutcome::DryRun {
            verdict,
            matched_rule,
            would_be_provider,
        } => {
            assert_eq!(verdict, "throttle");
            assert_eq!(matched_rule.as_deref(), Some("rate-limit"));
            assert_eq!(would_be_provider, "email");
        }
        other => panic!("expected DryRun, got {other:?}"),
    }
}

#[tokio::test]
async fn circuit_breaker_opens_after_failures_and_rejects() {
    let config = CircuitBreakerConfig {
        failure_threshold: 2,
        success_threshold: 1,
        recovery_timeout: Duration::from_secs(3600),
        fallback_provider: None,
    };
    let gw = build_circuit_breaker_gateway(config);

    // The provider always fails, so each dispatch records a failure.
    let outcome1 = gw.dispatch(test_action(), None).await.unwrap();
    assert!(matches!(outcome1, ActionOutcome::Failed(_)));

    let outcome2 = gw.dispatch(test_action(), None).await.unwrap();
    assert!(matches!(outcome2, ActionOutcome::Failed(_)));

    // Circuit is now open. Next dispatch should be rejected without
    // calling the provider.
    let outcome3 = gw.dispatch(test_action(), None).await.unwrap();
    match outcome3 {
        ActionOutcome::CircuitOpen {
            provider,
            fallback_chain,
        } => {
            assert_eq!(provider, "email");
            assert!(fallback_chain.is_empty());
        }
        other => panic!("expected CircuitOpen, got {other:?}"),
    }

    let snap = gw.metrics().snapshot();
    assert!(snap.circuit_open >= 1);
}

#[tokio::test]
async fn circuit_breaker_uses_fallback_when_open() {
    let config = CircuitBreakerConfig {
        failure_threshold: 1,
        success_threshold: 1,
        recovery_timeout: Duration::from_secs(3600),
        fallback_provider: Some("sms-fallback".into()),
    };
    let gw = build_circuit_breaker_fallback_gateway(config);

    // Trip the circuit with one failure.
    let outcome1 = gw.dispatch(test_action(), None).await.unwrap();
    assert!(matches!(outcome1, ActionOutcome::Failed(_)));

    // Now circuit is open. Next request should be rerouted to fallback.
    let outcome2 = gw.dispatch(test_action(), None).await.unwrap();
    match outcome2 {
        ActionOutcome::Rerouted {
            original_provider,
            new_provider,
            ..
        } => {
            assert_eq!(original_provider, "email");
            assert_eq!(new_provider, "sms-fallback");
        }
        other => panic!("expected Rerouted via fallback, got {other:?}"),
    }

    let snap = gw.metrics().snapshot();
    assert!(snap.circuit_fallbacks >= 1);
}

#[tokio::test]
async fn circuit_breaker_records_success() {
    let config = CircuitBreakerConfig {
        failure_threshold: 5,
        success_threshold: 1,
        recovery_timeout: Duration::from_secs(60),
        fallback_provider: None,
    };
    let store = Arc::new(MemoryStateStore::new());
    let lock = Arc::new(MemoryDistributedLock::new());

    // Use a healthy provider so executions succeed.
    let gw = GatewayBuilder::new()
        .state(store)
        .lock(lock)
        .rules(vec![])
        .provider(Arc::new(MockProvider::new("email")))
        .executor_config(ExecutorConfig {
            max_retries: 0,
            execution_timeout: Duration::from_secs(5),
            max_concurrent: 10,
            ..ExecutorConfig::default()
        })
        .circuit_breaker(config)
        .build()
        .expect("gateway should build");

    // Dispatch several successful actions.
    for _ in 0..5 {
        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(matches!(outcome, ActionOutcome::Executed(_)));
    }

    // Circuit should still be closed (successes don't trip it).
    let cb_registry = gw.circuit_breakers().expect("should have circuit breakers");
    let cb = cb_registry.get("email").expect("should have email breaker");
    assert_eq!(cb.state().await, CircuitState::Closed);
}

#[tokio::test]
async fn circuit_breaker_does_not_affect_unconfigured_providers() {
    let store = Arc::new(MemoryStateStore::new());
    let lock = Arc::new(MemoryDistributedLock::new());

    // Only configure circuit breaker for "sms-fallback", not "email".
    let gw = GatewayBuilder::new()
        .state(store)
        .lock(lock)
        .rules(vec![])
        .provider(Arc::new(MockProvider::new("email")))
        .provider(Arc::new(MockProvider::new("sms-fallback")))
        .executor_config(ExecutorConfig {
            max_retries: 0,
            execution_timeout: Duration::from_secs(5),
            max_concurrent: 10,
            ..ExecutorConfig::default()
        })
        // No circuit breaker configured at all.
        .build()
        .expect("gateway should build");

    // Without circuit breaker, dispatches should always go through.
    for _ in 0..10 {
        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(matches!(outcome, ActionOutcome::Executed(_)));
    }

    assert!(gw.circuit_breakers().is_none());
}

#[tokio::test]
async fn builder_creates_circuit_breakers_for_all_providers() {
    let store = Arc::new(MemoryStateStore::new());
    let lock = Arc::new(MemoryDistributedLock::new());

    let gw = GatewayBuilder::new()
        .state(store)
        .lock(lock)
        .rules(vec![])
        .provider(Arc::new(MockProvider::new("email")))
        .provider(Arc::new(MockProvider::new("sms-fallback")))
        .provider(Arc::new(MockProvider::new("webhook")))
        .circuit_breaker(CircuitBreakerConfig::default())
        .build()
        .expect("gateway should build");

    let registry = gw.circuit_breakers().expect("should have registry");
    assert_eq!(registry.len(), 3);
    assert!(registry.get("email").is_some());
    assert!(registry.get("sms-fallback").is_some());
    assert!(registry.get("webhook").is_some());
}

#[tokio::test]
async fn builder_applies_per_provider_override() {
    let store = Arc::new(MemoryStateStore::new());
    let lock = Arc::new(MemoryDistributedLock::new());

    let custom = CircuitBreakerConfig {
        failure_threshold: 10,
        success_threshold: 3,
        recovery_timeout: Duration::from_secs(120),
        fallback_provider: Some("webhook".into()),
    };

    let gw = GatewayBuilder::new()
        .state(store)
        .lock(lock)
        .rules(vec![])
        .provider(Arc::new(MockProvider::new("email")))
        .provider(Arc::new(MockProvider::new("webhook")))
        .circuit_breaker(CircuitBreakerConfig::default())
        .circuit_breaker_provider("email", custom)
        .build()
        .expect("gateway should build");

    let registry = gw.circuit_breakers().expect("should have registry");
    let email_cb = registry.get("email").expect("should have email breaker");
    assert_eq!(email_cb.config().failure_threshold, 10);
    assert_eq!(email_cb.config().success_threshold, 3);
    assert_eq!(
        email_cb.config().fallback_provider.as_deref(),
        Some("webhook")
    );

    // Webhook should have default config.
    let webhook_cb = registry
        .get("webhook")
        .expect("should have webhook breaker");
    assert_eq!(webhook_cb.config().failure_threshold, 5); // default
}

#[tokio::test]
async fn circuit_breaker_half_open_allows_probe_then_reopens() {
    let config = CircuitBreakerConfig {
        failure_threshold: 1,
        success_threshold: 1,
        recovery_timeout: Duration::ZERO, // Immediate transition for testing
        fallback_provider: None,
    };
    let store = Arc::new(MemoryStateStore::new());
    let lock = Arc::new(MemoryDistributedLock::new());

    // Use a failing provider to trip the circuit.
    let gw = GatewayBuilder::new()
        .state(store.clone())
        .lock(lock.clone())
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

    // Trip the circuit.
    let outcome = gw.dispatch(test_action(), None).await.unwrap();
    assert!(matches!(outcome, ActionOutcome::Failed(_)));

    let registry = gw.circuit_breakers().expect("should have registry");
    let cb = registry.get("email").expect("should have email breaker");
    assert_eq!(cb.state().await, CircuitState::Open);

    // With recovery_timeout=ZERO, the next dispatch transitions to
    // HalfOpen internally, allows the probe (provider still fails),
    // and records the failure -> back to Open.
    let outcome2 = gw.dispatch(test_action(), None).await.unwrap();
    assert!(matches!(outcome2, ActionOutcome::Failed(_)));
    assert_eq!(cb.state().await, CircuitState::Open);

    // While a probe is NOT in flight, the next dispatch can try again.
    // The probe failed above which cleared probe_in_flight, so another
    // dispatch will attempt another probe.
    let outcome3 = gw.dispatch(test_action(), None).await.unwrap();
    assert!(matches!(outcome3, ActionOutcome::Failed(_)));
    assert_eq!(cb.state().await, CircuitState::Open);
}
