use super::*;

#[tokio::test]
async fn quota_warns_when_exceeded() {
    let policy = make_quota_policy(
        "notifications",
        "tenant-1",
        2,
        acteon_core::QuotaWindow::Hourly,
        acteon_core::OverageBehavior::Warn,
        true,
    );
    let gw = build_gateway_with_quota(vec![policy]);

    // Dispatch 3 actions — all should succeed because Warn doesn't block.
    for i in 0..3 {
        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(
            matches!(outcome, ActionOutcome::Executed(_)),
            "dispatch {i} should succeed with Warn overage behavior"
        );
    }

    let snap = gw.metrics().snapshot();
    assert_eq!(snap.executed, 3);
    assert_eq!(
        snap.quota_warned, 1,
        "third dispatch should trigger a quota warning"
    );
    assert_eq!(
        snap.quota_exceeded, 0,
        "Warn behavior should not increment exceeded"
    );
}

#[tokio::test]
async fn quota_allows_when_under_limit() {
    let policy = make_quota_policy(
        "notifications",
        "tenant-1",
        10,
        acteon_core::QuotaWindow::Hourly,
        acteon_core::OverageBehavior::Block,
        true,
    );
    let gw = build_gateway_with_quota(vec![policy]);

    // Dispatch 5 actions — all well under the limit of 10.
    for i in 0..5 {
        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(
            matches!(outcome, ActionOutcome::Executed(_)),
            "dispatch {i} should succeed under quota limit"
        );
    }

    let snap = gw.metrics().snapshot();
    assert_eq!(snap.executed, 5);
    assert_eq!(snap.quota_exceeded, 0);
    assert_eq!(snap.quota_warned, 0);
}

#[tokio::test]
async fn quota_ignores_disabled_policy() {
    let policy = make_quota_policy(
        "notifications",
        "tenant-1",
        2,
        acteon_core::QuotaWindow::Hourly,
        acteon_core::OverageBehavior::Block,
        false, // disabled
    );
    let gw = build_gateway_with_quota(vec![policy]);

    // Even though max_actions=2, the disabled policy should be ignored.
    for i in 0..5 {
        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(
            matches!(outcome, ActionOutcome::Executed(_)),
            "dispatch {i} should succeed with disabled quota policy"
        );
    }

    let snap = gw.metrics().snapshot();
    assert_eq!(snap.executed, 5);
    assert_eq!(snap.quota_exceeded, 0);
}

#[tokio::test]
async fn quota_independent_per_tenant() {
    let policy_a = make_quota_policy(
        "notifications",
        "tenant-a",
        2,
        acteon_core::QuotaWindow::Hourly,
        acteon_core::OverageBehavior::Block,
        true,
    );
    let policy_b = make_quota_policy(
        "notifications",
        "tenant-b",
        3,
        acteon_core::QuotaWindow::Hourly,
        acteon_core::OverageBehavior::Block,
        true,
    );
    let gw = build_gateway_with_quota(vec![policy_a, policy_b]);

    let action_a = || {
        Action::new(
            "notifications",
            "tenant-a",
            "email",
            "send_email",
            serde_json::json!({"to": "a@example.com"}),
        )
    };
    let action_b = || {
        Action::new(
            "notifications",
            "tenant-b",
            "email",
            "send_email",
            serde_json::json!({"to": "b@example.com"}),
        )
    };

    // Tenant A: 2 succeed, 3rd blocked.
    for _ in 0..2 {
        let outcome = gw.dispatch(action_a(), None).await.unwrap();
        assert!(matches!(outcome, ActionOutcome::Executed(_)));
    }
    let outcome_a3 = gw.dispatch(action_a(), None).await.unwrap();
    assert!(
        matches!(outcome_a3, ActionOutcome::QuotaExceeded { .. }),
        "tenant-a third dispatch should be blocked"
    );

    // Tenant B should still have quota remaining — 3 succeed, 4th blocked.
    for _ in 0..3 {
        let outcome = gw.dispatch(action_b(), None).await.unwrap();
        assert!(matches!(outcome, ActionOutcome::Executed(_)));
    }
    let outcome_b4 = gw.dispatch(action_b(), None).await.unwrap();
    assert!(
        matches!(outcome_b4, ActionOutcome::QuotaExceeded { .. }),
        "tenant-b fourth dispatch should be blocked"
    );

    let snap = gw.metrics().snapshot();
    assert_eq!(snap.executed, 5, "2 from tenant-a + 3 from tenant-b");
    assert_eq!(snap.quota_exceeded, 2, "one block per tenant");
}

#[tokio::test]
async fn quota_degrades_when_exceeded() {
    let policy = make_quota_policy(
        "notifications",
        "tenant-1",
        2,
        acteon_core::QuotaWindow::Hourly,
        acteon_core::OverageBehavior::Degrade {
            fallback_provider: "sms-fallback".into(),
        },
        true,
    );
    // Need both providers registered so the gateway builds cleanly.
    let store = Arc::new(MemoryStateStore::new());
    let lock = Arc::new(MemoryDistributedLock::new());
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
        .quota_policies(vec![policy])
        .build()
        .expect("gateway should build");

    // First 2 dispatches succeed normally on the primary provider.
    for i in 0..2 {
        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(
            matches!(outcome, ActionOutcome::Executed(_)),
            "dispatch {i} should succeed within quota"
        );
    }

    // 3rd dispatch: the quota is exceeded on the primary
    // provider, but Degrade semantics re-route to the fallback
    // and actually execute there. The caller sees a regular
    // Executed outcome, not QuotaExceeded — the fix for the
    // pre-Phase-3 bug where degraded dispatches were silently
    // dropped.
    let outcome = gw.dispatch(test_action(), None).await.unwrap();
    assert!(
        matches!(outcome, ActionOutcome::Executed(_)),
        "degrade should re-dispatch through the fallback provider, got {outcome:?}"
    );

    let snap = gw.metrics().snapshot();
    assert_eq!(
        snap.executed, 3,
        "2 on primary + 1 on fallback after degrade"
    );
    assert_eq!(snap.quota_degraded, 1, "one degrade event recorded");
    assert_eq!(
        snap.quota_exceeded, 0,
        "Degrade does not increment the exceeded counter"
    );
}

#[tokio::test]
async fn invalid_or_blocked_quota_indexes_fail_closed_before_provider_execution() {
    for raw in [
        "{invalid}".to_owned(),
        serde_json::json!({"format": "acteon.quota-index.blocked.v1", "namespace": "notifications",
            "tenant": "tenant-1", "ids": []})
        .to_string(),
        serde_json::to_string(&vec!["policy"; acteon_core::MAX_POLICIES_PER_BUCKET + 1]).unwrap(),
    ] {
        let gw = build_gateway_with_quota(vec![]);
        gw.state_store()
            .set(
                &acteon_state::quotas::index_key("notifications", "tenant-1"),
                &raw,
                None,
            )
            .await
            .unwrap();
        assert!(matches!(
            gw.dispatch(test_action(), None).await,
            Err(crate::GatewayError::Configuration(_))
        ));
        assert_eq!(gw.metrics().snapshot().executed, 0);
    }
}

#[tokio::test]
async fn cleanup_repairs_a_legacy_orphan_before_cold_quota_enforcement() {
    let policy = make_quota_policy(
        "notifications",
        "tenant-1",
        1,
        acteon_core::QuotaWindow::Hourly,
        acteon_core::OverageBehavior::Block,
        true,
    );
    let gw = Arc::new(build_gateway_with_quota(vec![]));
    gw.state_store()
        .set(
            &acteon_state::quotas::policy_key(&policy.id),
            &serde_json::to_string(&policy).unwrap(),
            None,
        )
        .await
        .unwrap();
    let (_, rx) = tokio::sync::mpsc::channel(1);
    let mut processor = crate::BackgroundProcessor::new(
        crate::BackgroundConfig::default(),
        gw.group_manager(),
        gw.state_store().clone(),
        gw.metrics_arc(),
        vec![],
        rx,
    )
    .with_gateway(gw.clone());
    processor.tick(crate::BackgroundJob::Cleanup).await.unwrap();
    assert!(matches!(
        gw.dispatch(test_action(), None).await.unwrap(),
        ActionOutcome::Executed(_)
    ));
    assert!(matches!(
        gw.dispatch(test_action(), None).await.unwrap(),
        ActionOutcome::QuotaExceeded { .. }
    ));
}

#[tokio::test]
async fn quota_passes_through_when_no_policy() {
    // Build a gateway with no quota policies at all.
    let gw = build_gateway_with_quota(vec![]);

    // All dispatches should succeed — no quota enforcement.
    for i in 0..10 {
        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(
            matches!(outcome, ActionOutcome::Executed(_)),
            "dispatch {i} should succeed with no quota policy"
        );
    }

    let snap = gw.metrics().snapshot();
    assert_eq!(snap.executed, 10);
    assert_eq!(snap.quota_exceeded, 0);
    assert_eq!(snap.quota_warned, 0);
    assert_eq!(snap.quota_degraded, 0);
}

#[tokio::test]
async fn dry_run_skips_quota_check() {
    let policy = make_quota_policy(
        "notifications",
        "tenant-1",
        1,
        acteon_core::QuotaWindow::Hourly,
        acteon_core::OverageBehavior::Block,
        true,
    );
    let gw = build_gateway_with_quota(vec![policy]);

    // Use up the single allowed action.
    let outcome = gw.dispatch(test_action(), None).await.unwrap();
    assert!(matches!(outcome, ActionOutcome::Executed(_)));

    // Normal dispatch should now be blocked.
    let outcome = gw.dispatch(test_action(), None).await.unwrap();
    assert!(matches!(outcome, ActionOutcome::QuotaExceeded { .. }));

    // Dry-run should bypass quota and return DryRun verdict.
    let outcome = gw.dispatch_dry_run(test_action(), None).await.unwrap();
    assert!(
        matches!(outcome, ActionOutcome::DryRun { .. }),
        "dry-run should skip quota check and return DryRun, got {outcome:?}"
    );

    let snap = gw.metrics().snapshot();
    assert_eq!(
        snap.quota_exceeded, 1,
        "only the real dispatch should count"
    );
}

#[tokio::test]
async fn per_provider_quota_scopes_only_matching_provider() {
    // A slack-scoped policy should not count email dispatches.
    let slack_policy = make_quota_policy_for_provider(
        "notifications",
        "tenant-1",
        "slack",
        2,
        acteon_core::QuotaWindow::Hourly,
        acteon_core::OverageBehavior::Block,
        true,
    );
    let gw = build_gateway_with_two_providers(vec![slack_policy]);

    // 5 email dispatches — should NOT count against the slack policy.
    for _ in 0..5 {
        let outcome = gw
            .dispatch(action_for_provider("email"), None)
            .await
            .unwrap();
        assert!(
            matches!(outcome, ActionOutcome::Executed(_)),
            "email dispatches must ignore a slack-scoped policy"
        );
    }

    // 2 slack dispatches succeed (within slack cap).
    for _ in 0..2 {
        let outcome = gw
            .dispatch(action_for_provider("slack"), None)
            .await
            .unwrap();
        assert!(matches!(outcome, ActionOutcome::Executed(_)));
    }

    // 3rd slack dispatch is blocked.
    let outcome = gw
        .dispatch(action_for_provider("slack"), None)
        .await
        .unwrap();
    assert!(matches!(outcome, ActionOutcome::QuotaExceeded { .. }));

    let snap = gw.metrics().snapshot();
    assert_eq!(snap.executed, 7);
    assert_eq!(snap.quota_exceeded, 1);
}

#[tokio::test]
async fn generic_and_provider_scoped_policies_stack() {
    // Generic tenant cap of 10, plus an 3/hour burst cap on slack.
    // Slack dispatches are enforced by both; other providers
    // only by the generic cap.
    let generic = make_quota_policy(
        "notifications",
        "tenant-1",
        10,
        acteon_core::QuotaWindow::Hourly,
        acteon_core::OverageBehavior::Block,
        true,
    );
    let slack_burst = make_quota_policy_for_provider(
        "notifications",
        "tenant-1",
        "slack",
        3,
        acteon_core::QuotaWindow::Hourly,
        acteon_core::OverageBehavior::Block,
        true,
    );
    let gw = build_gateway_with_two_providers(vec![generic, slack_burst]);

    // 3 slack dispatches ok (slack burst limit met, generic at 3/10).
    for _ in 0..3 {
        let outcome = gw
            .dispatch(action_for_provider("slack"), None)
            .await
            .unwrap();
        assert!(matches!(outcome, ActionOutcome::Executed(_)));
    }

    // 4th slack dispatch hits the slack burst cap — blocked.
    let outcome = gw
        .dispatch(action_for_provider("slack"), None)
        .await
        .unwrap();
    assert!(matches!(outcome, ActionOutcome::QuotaExceeded { .. }));

    // Blocked request should NOT have consumed any budget on the
    // generic cap (rollback semantics). Email can still dispatch
    // 7 more times before hitting the generic cap of 10.
    for _ in 0..7 {
        let outcome = gw
            .dispatch(action_for_provider("email"), None)
            .await
            .unwrap();
        assert!(
            matches!(outcome, ActionOutcome::Executed(_)),
            "generic cap should not include the blocked slack attempt"
        );
    }

    // 11th total dispatch across any provider — generic cap blocks.
    let outcome = gw
        .dispatch(action_for_provider("email"), None)
        .await
        .unwrap();
    assert!(
        matches!(outcome, ActionOutcome::QuotaExceeded { .. }),
        "generic cap should kick in after 3 slack + 7 email = 10 dispatches"
    );

    let snap = gw.metrics().snapshot();
    assert_eq!(snap.executed, 10);
    assert_eq!(snap.quota_exceeded, 2);
}

#[tokio::test]
async fn blocked_dispatch_rolls_back_all_applicable_counters() {
    // When one policy blocks, every counter incremented during
    // the call must be rolled back so the blocked dispatch does
    // not consume any budget on the sibling policies.
    let generic = make_quota_policy(
        "notifications",
        "tenant-1",
        100,
        acteon_core::QuotaWindow::Hourly,
        acteon_core::OverageBehavior::Warn,
        true,
    );
    let slack = make_quota_policy_for_provider(
        "notifications",
        "tenant-1",
        "slack",
        1,
        acteon_core::QuotaWindow::Hourly,
        acteon_core::OverageBehavior::Block,
        true,
    );
    let gw = build_gateway_with_two_providers(vec![generic, slack]);

    // First slack dispatch succeeds.
    let outcome = gw
        .dispatch(action_for_provider("slack"), None)
        .await
        .unwrap();
    assert!(matches!(outcome, ActionOutcome::Executed(_)));

    // Second slack dispatch hits the slack block — should roll
    // back both the slack counter (no effect, since block fires)
    // AND the generic counter. After this, 99 email dispatches
    // should still fit under the generic cap of 100.
    let outcome = gw
        .dispatch(action_for_provider("slack"), None)
        .await
        .unwrap();
    assert!(matches!(outcome, ActionOutcome::QuotaExceeded { .. }));

    for _ in 0..99 {
        let outcome = gw
            .dispatch(action_for_provider("email"), None)
            .await
            .unwrap();
        assert!(matches!(outcome, ActionOutcome::Executed(_)));
    }

    let snap = gw.metrics().snapshot();
    // 1 slack + 99 email = 100 executed.
    assert_eq!(snap.executed, 100);
    assert_eq!(snap.quota_exceeded, 1, "slack block");
}

#[tokio::test]
async fn degrade_fallback_still_enforces_fallback_provider_quota() {
    // Primary has a degrade-to-fallback policy. The fallback
    // provider ALSO has its own per-provider block policy.
    // Without the fallback re-check, a degraded dispatch
    // would silently bypass the fallback's rate limit; this
    // test proves it does not.
    let primary_degrade = make_quota_policy_for_provider(
        "notifications",
        "tenant-1",
        "email",
        1,
        acteon_core::QuotaWindow::Hourly,
        acteon_core::OverageBehavior::Degrade {
            fallback_provider: "slack".into(),
        },
        true,
    );
    let fallback_block = make_quota_policy_for_provider(
        "notifications",
        "tenant-1",
        "slack",
        1,
        acteon_core::QuotaWindow::Hourly,
        acteon_core::OverageBehavior::Block,
        true,
    );
    let gw = build_gateway_with_two_providers(vec![primary_degrade, fallback_block]);

    // 1st email dispatch: within primary cap, executes on email.
    let outcome = gw
        .dispatch(action_for_provider("email"), None)
        .await
        .unwrap();
    assert!(matches!(outcome, ActionOutcome::Executed(_)));

    // 2nd email dispatch: exceeds primary → degrades to slack.
    // Slack cap is 1 and has not been used, so it executes on slack.
    let outcome = gw
        .dispatch(action_for_provider("email"), None)
        .await
        .unwrap();
    assert!(
        matches!(outcome, ActionOutcome::Executed(_)),
        "first degrade should succeed on fallback"
    );

    // 3rd email dispatch: exceeds primary → degrades to slack,
    // but slack cap is now also exhausted → block wins.
    let outcome = gw
        .dispatch(action_for_provider("email"), None)
        .await
        .unwrap();
    match outcome {
        ActionOutcome::QuotaExceeded {
            overage_behavior, ..
        } => {
            assert_eq!(
                overage_behavior, "block",
                "fallback provider's block policy must apply"
            );
        }
        other => panic!("expected the fallback's block policy to fire, got {other:?}"),
    }
}

#[tokio::test]
async fn strictest_policy_wins_block_over_warn() {
    // Generic warn cap and slack block cap. When a slack dispatch
    // exceeds both, the block outcome must win over warn.
    let generic = make_quota_policy(
        "notifications",
        "tenant-1",
        1,
        acteon_core::QuotaWindow::Hourly,
        acteon_core::OverageBehavior::Warn,
        true,
    );
    let slack_block = make_quota_policy_for_provider(
        "notifications",
        "tenant-1",
        "slack",
        1,
        acteon_core::QuotaWindow::Hourly,
        acteon_core::OverageBehavior::Block,
        true,
    );
    let gw = build_gateway_with_two_providers(vec![generic, slack_block]);

    // First slack dispatch succeeds.
    let _ = gw
        .dispatch(action_for_provider("slack"), None)
        .await
        .unwrap();

    // Second slack dispatch exceeds both policies — block wins.
    let outcome = gw
        .dispatch(action_for_provider("slack"), None)
        .await
        .unwrap();
    match outcome {
        ActionOutcome::QuotaExceeded {
            overage_behavior, ..
        } => {
            assert_eq!(overage_behavior, "block");
        }
        other => panic!("expected QuotaExceeded (block), got {other:?}"),
    }
}

#[tokio::test]
async fn provider_metrics_recorded_on_dispatch() {
    let store = Arc::new(MemoryStateStore::new());
    let lock = Arc::new(MemoryDistributedLock::new());

    let gw = GatewayBuilder::new()
        .state(store)
        .lock(lock)
        .provider(Arc::new(SlowProvider::new("email", 50)))
        .provider(Arc::new(FailingProvider::new("sms")))
        .executor_config(ExecutorConfig {
            max_retries: 0,
            execution_timeout: Duration::from_secs(5),
            max_concurrent: 10,
            ..ExecutorConfig::default()
        })
        .build()
        .expect("gateway should build");

    // Dispatch successful action to email provider
    let action1 = Action::new(
        "notifications",
        "tenant-1",
        "email",
        "send_email",
        serde_json::json!({"to": "user@example.com"}),
    );
    let outcome1 = gw.dispatch(action1, None).await.unwrap();
    assert!(matches!(outcome1, ActionOutcome::Executed(_)));

    // Dispatch another successful action
    let action2 = Action::new(
        "notifications",
        "tenant-1",
        "email",
        "send_email",
        serde_json::json!({"to": "admin@example.com"}),
    );
    let outcome2 = gw.dispatch(action2, None).await.unwrap();
    assert!(matches!(outcome2, ActionOutcome::Executed(_)));

    // Dispatch failing action to sms provider
    let action3 = Action::new(
        "notifications",
        "tenant-1",
        "sms",
        "send_sms",
        serde_json::json!({"to": "+1234567890"}),
    );
    let outcome3 = gw.dispatch(action3, None).await.unwrap();
    assert!(matches!(outcome3, ActionOutcome::Failed { .. }));

    // Check provider metrics
    let provider_stats = gw.provider_metrics().snapshot();

    // Email provider should have 2 successes
    let email_stats = provider_stats
        .get("email")
        .expect("email provider should exist");
    assert_eq!(email_stats.total_requests, 2);
    assert_eq!(email_stats.successes, 2);
    assert_eq!(email_stats.failures, 0);
    assert!((email_stats.success_rate - 100.0).abs() < f64::EPSILON);
    assert!(
        email_stats.avg_latency_ms > 0.0,
        "should have recorded latency"
    );
    assert!(email_stats.p50_latency_ms > 0.0, "p50 should be computed");
    assert!(
        email_stats.last_request_at.is_some(),
        "should have timestamp"
    );
    assert!(email_stats.last_error.is_none(), "no errors recorded");

    // SMS provider should have 1 failure
    let sms_stats = provider_stats
        .get("sms")
        .expect("sms provider should exist");
    assert_eq!(sms_stats.total_requests, 1);
    assert_eq!(sms_stats.successes, 0);
    assert_eq!(sms_stats.failures, 1);
    assert!((sms_stats.success_rate - 0.0).abs() < f64::EPSILON);
    assert!(sms_stats.last_error.is_some(), "should have error message");
    assert!(
        sms_stats
            .last_error
            .as_ref()
            .unwrap()
            .contains("intentional failure")
    );

    // Gateway metrics should also reflect executions
    let gateway_snap = gw.metrics().snapshot();
    assert_eq!(gateway_snap.dispatched, 3);
    assert_eq!(gateway_snap.executed, 2);
    assert_eq!(gateway_snap.failed, 1);
}

#[tokio::test]
async fn provider_metrics_records_rerouted_provider() {
    let store = Arc::new(MemoryStateStore::new());
    let lock = Arc::new(MemoryDistributedLock::new());

    let rules = vec![Rule::new(
        "reroute-to-sms",
        Expr::Bool(true),
        RuleAction::Reroute {
            target_provider: "sms-fallback".into(),
        },
    )];

    let gw = GatewayBuilder::new()
        .state(store)
        .lock(lock)
        .rules(rules)
        .provider(Arc::new(MockProvider::new("email")))
        .provider(Arc::new(MockProvider::new("sms-fallback")))
        .executor_config(ExecutorConfig {
            max_retries: 0,
            execution_timeout: Duration::from_secs(5),
            max_concurrent: 10,
            ..ExecutorConfig::default()
        })
        .build()
        .expect("gateway should build");

    // Dispatch action that will be rerouted
    let action = Action::new(
        "notifications",
        "tenant-1",
        "email",
        "send_email",
        serde_json::json!({"to": "user@example.com"}),
    );
    let outcome = gw.dispatch(action, None).await.unwrap();
    assert!(matches!(outcome, ActionOutcome::Rerouted { .. }));

    // Provider metrics should record stats for the rerouted provider (sms-fallback), not email
    let provider_stats = gw.provider_metrics().snapshot();

    // Email provider should have no stats (action was rerouted before execution)
    assert!(
        provider_stats.get("email").is_none(),
        "email provider should not have executed"
    );

    // SMS fallback provider should have stats
    let sms_stats = provider_stats
        .get("sms-fallback")
        .expect("sms-fallback should exist");
    assert_eq!(sms_stats.total_requests, 1);
    assert_eq!(sms_stats.successes, 1);
}

#[tokio::test]
async fn provider_metrics_multiple_providers_concurrent() {
    let store = Arc::new(MemoryStateStore::new());
    let lock = Arc::new(MemoryDistributedLock::new());

    let gw = GatewayBuilder::new()
        .state(store)
        .lock(lock)
        .provider(Arc::new(MockProvider::new("email")))
        .provider(Arc::new(MockProvider::new("slack")))
        .provider(Arc::new(MockProvider::new("pagerduty")))
        .executor_config(ExecutorConfig {
            max_retries: 0,
            execution_timeout: Duration::from_secs(5),
            max_concurrent: 50,
            ..ExecutorConfig::default()
        })
        .build()
        .expect("gateway should build");

    // Dispatch actions concurrently to different providers
    let gw = Arc::new(gw);
    let mut handles = Vec::new();

    for i in 0..30 {
        let gw_clone = Arc::clone(&gw);
        let handle = tokio::spawn(async move {
            let provider = match i % 3 {
                0 => "email",
                1 => "slack",
                _ => "pagerduty",
            };
            let action = Action::new(
                "notifications",
                "tenant-1",
                provider,
                "send_notification",
                serde_json::json!({"id": i}),
            );
            gw_clone.dispatch(action, None).await
        });
        handles.push(handle);
    }

    // Wait for all dispatches to complete
    for handle in handles {
        let outcome = handle.await.expect("task should complete").unwrap();
        assert!(matches!(outcome, ActionOutcome::Executed(_)));
    }

    // Check that all three providers have stats recorded
    let provider_stats = gw.provider_metrics().snapshot();
    assert_eq!(provider_stats.len(), 3, "should have stats for 3 providers");

    for provider in ["email", "slack", "pagerduty"] {
        let stats = provider_stats.get(provider).expect("provider should exist");
        assert_eq!(
            stats.total_requests, 10,
            "each provider should have 10 requests"
        );
        assert_eq!(stats.successes, 10);
        assert_eq!(stats.failures, 0);
    }

    // Gateway metrics
    let gateway_snap = gw.metrics().snapshot();
    assert_eq!(gateway_snap.dispatched, 30);
    assert_eq!(gateway_snap.executed, 30);
}
