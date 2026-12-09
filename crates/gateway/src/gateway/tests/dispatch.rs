use super::*;

// -- Tests ----------------------------------------------------------------

#[tokio::test]
async fn dispatch_lock_guard_releases_lock_on_drop() {
    // An early-return / error path in dispatch_inner drops the
    // DispatchLockGuard without an explicit take()+release. The Drop must
    // still free the lock, so a retry that reuses the same action.id is not
    // blocked until the 30s TTL lapses.
    use acteon_state::DistributedLock;
    let lock: Arc<dyn DistributedLock> = Arc::new(MemoryDistributedLock::new());
    let g = lock
        .acquire("leak-test", Duration::from_secs(30), Duration::from_secs(5))
        .await
        .expect("first acquire should succeed");
    {
        let _wrapper = crate::gateway::DispatchLockGuard(Some(g));
        // dropped here without take() — simulates a `?` early return
    }
    // The release is spawned onto the runtime; yield so it runs.
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    let again = lock
        .acquire("leak-test", Duration::from_secs(30), Duration::from_secs(2))
        .await;
    assert!(
        again.is_ok(),
        "lock must be re-acquirable after the guard wrapper is dropped"
    );
}

#[tokio::test]
async fn dispatch_allow_no_rules() {
    let gw = build_gateway(vec![]);
    let outcome = gw.dispatch(test_action(), None).await.unwrap();
    assert!(
        matches!(outcome, ActionOutcome::Executed(_)),
        "no rules should default to Allow and execute"
    );

    let snap = gw.metrics().snapshot();
    assert_eq!(snap.dispatched, 1);
    assert_eq!(snap.executed, 1);
}

#[tokio::test]
async fn dispatch_dedup_second_is_deduplicated() {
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

    // First dispatch should execute.
    let outcome1 = gw.dispatch(action.clone(), None).await.unwrap();
    assert!(matches!(outcome1, ActionOutcome::Executed(_)));

    // Second dispatch with same dedup key should be deduplicated.
    let outcome2 = gw.dispatch(action, None).await.unwrap();
    assert!(matches!(outcome2, ActionOutcome::Deduplicated));

    let snap = gw.metrics().snapshot();
    assert_eq!(snap.dispatched, 2);
    assert_eq!(snap.executed, 1);
    assert_eq!(snap.deduplicated, 1);
}

#[tokio::test]
async fn dispatch_suppress() {
    let rules = vec![Rule::new(
        "block-all",
        Expr::Bool(true),
        RuleAction::Suppress,
    )];
    let gw = build_gateway(rules);

    let outcome = gw.dispatch(test_action(), None).await.unwrap();
    assert!(matches!(outcome, ActionOutcome::Suppressed { .. }));

    let snap = gw.metrics().snapshot();
    assert_eq!(snap.suppressed, 1);
}

#[tokio::test]
async fn dispatch_deny_maps_to_suppressed() {
    let rules = vec![Rule::new("deny-all", Expr::Bool(true), RuleAction::Deny)];
    let gw = build_gateway(rules);

    let outcome = gw.dispatch(test_action(), None).await.unwrap();
    match outcome {
        ActionOutcome::Suppressed { rule } => {
            assert_eq!(rule, "deny-all");
        }
        other => panic!("expected Suppressed, got {other:?}"),
    }
}

#[tokio::test]
async fn dispatch_reroute() {
    let rules = vec![Rule::new(
        "reroute-sms",
        Expr::Bool(true),
        RuleAction::Reroute {
            target_provider: "sms-fallback".into(),
        },
    )];
    let gw = build_gateway(rules);

    let outcome = gw.dispatch(test_action(), None).await.unwrap();
    match outcome {
        ActionOutcome::Rerouted {
            original_provider,
            new_provider,
            ..
        } => {
            assert_eq!(original_provider, "email");
            assert_eq!(new_provider, "sms-fallback");
        }
        other => panic!("expected Rerouted, got {other:?}"),
    }

    let snap = gw.metrics().snapshot();
    assert_eq!(snap.rerouted, 1);
}

#[tokio::test]
async fn dispatch_throttle() {
    let max = 5;
    let rules = vec![Rule::new(
        "rate-limit",
        Expr::Bool(true),
        RuleAction::Throttle {
            max_count: max,
            window_seconds: 60,
        },
    )];
    let gw = build_gateway(rules);

    // First `max` dispatches should execute.
    for i in 0..max {
        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(
            matches!(outcome, ActionOutcome::Executed(_)),
            "dispatch {i} should execute, got {outcome:?}"
        );
    }

    // Next dispatch should be throttled.
    let outcome = gw.dispatch(test_action(), None).await.unwrap();
    match outcome {
        ActionOutcome::Throttled { retry_after } => {
            assert_eq!(retry_after, Duration::from_secs(60));
        }
        other => panic!("expected Throttled, got {other:?}"),
    }

    let snap = gw.metrics().snapshot();
    assert_eq!(snap.executed, max);
    assert_eq!(snap.throttled, 1);
}

#[tokio::test]
async fn throttle_allows_up_to_max_count() {
    let max = 3;
    let rules = vec![Rule::new(
        "exact-limit",
        Expr::Bool(true),
        RuleAction::Throttle {
            max_count: max,
            window_seconds: 120,
        },
    )];
    let gw = build_gateway(rules);

    for _ in 0..max {
        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(matches!(outcome, ActionOutcome::Executed(_)));
    }

    let snap = gw.metrics().snapshot();
    assert_eq!(snap.executed, max);
    assert_eq!(snap.throttled, 0);
}

#[tokio::test]
async fn throttle_different_rules_have_separate_counters() {
    let rules_a = vec![Rule::new(
        "limit-a",
        Expr::Bool(true),
        RuleAction::Throttle {
            max_count: 1,
            window_seconds: 60,
        },
    )];
    let rules_b = vec![Rule::new(
        "limit-b",
        Expr::Bool(true),
        RuleAction::Throttle {
            max_count: 1,
            window_seconds: 60,
        },
    )];

    // Two gateways sharing the same state store but with different rule names.
    let state: Arc<dyn acteon_state::StateStore> = Arc::new(MemoryStateStore::new());
    let lock: Arc<dyn acteon_state::DistributedLock> = Arc::new(MemoryDistributedLock::new());

    let gw_a = GatewayBuilder::new()
        .state(Arc::clone(&state))
        .lock(Arc::clone(&lock))
        .provider(Arc::new(MockProvider::new("email")))
        .rules(rules_a)
        .executor_config(ExecutorConfig {
            max_retries: 0,
            execution_timeout: Duration::from_secs(5),
            max_concurrent: 10,
            ..ExecutorConfig::default()
        })
        .build()
        .expect("gateway a should build");
    let gw_b = GatewayBuilder::new()
        .state(Arc::clone(&state))
        .lock(Arc::clone(&lock))
        .provider(Arc::new(MockProvider::new("email")))
        .rules(rules_b)
        .executor_config(ExecutorConfig {
            max_retries: 0,
            execution_timeout: Duration::from_secs(5),
            max_concurrent: 10,
            ..ExecutorConfig::default()
        })
        .build()
        .expect("gateway b should build");

    // Both should allow their first dispatch.
    let out_a = gw_a.dispatch(test_action(), None).await.unwrap();
    assert!(matches!(out_a, ActionOutcome::Executed(_)));

    let out_b = gw_b.dispatch(test_action(), None).await.unwrap();
    assert!(matches!(out_b, ActionOutcome::Executed(_)));

    // Both should throttle the second.
    let out_a2 = gw_a.dispatch(test_action(), None).await.unwrap();
    assert!(matches!(out_a2, ActionOutcome::Throttled { .. }));

    let out_b2 = gw_b.dispatch(test_action(), None).await.unwrap();
    assert!(matches!(out_b2, ActionOutcome::Throttled { .. }));
}

#[tokio::test]
async fn dispatch_provider_not_found() {
    let gw = build_gateway(vec![]);

    // Action targeting a provider that is not registered.
    let mut action = test_action();
    action.provider = "nonexistent".into();

    let outcome = gw.dispatch(action, None).await.unwrap();
    assert!(
        matches!(outcome, ActionOutcome::Failed(_)),
        "missing provider should produce Failed outcome"
    );

    let snap = gw.metrics().snapshot();
    assert_eq!(snap.failed, 1);
}

#[tokio::test]
async fn dispatch_reroute_provider_not_found() {
    let rules = vec![Rule::new(
        "reroute-missing",
        Expr::Bool(true),
        RuleAction::Reroute {
            target_provider: "does-not-exist".into(),
        },
    )];
    let gw = build_gateway(rules);

    let result = gw.dispatch(test_action(), None).await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(
        err.to_string().contains("does-not-exist"),
        "error should mention the missing provider"
    );
}

#[tokio::test]
async fn dispatch_modify_stub_executes() {
    let rules = vec![Rule::new(
        "modify-stub",
        Expr::Bool(true),
        RuleAction::Modify {
            changes: serde_json::json!({"priority": "high"}),
        },
    )];
    let (gw, captured) = build_capturing_gateway(rules);

    let outcome = gw.dispatch(test_action(), None).await.unwrap();
    assert!(
        matches!(outcome, ActionOutcome::Executed(_)),
        "modify should execute the action"
    );

    let payloads = captured.lock().unwrap();
    assert_eq!(payloads.len(), 1);
    assert_eq!(payloads[0]["priority"], "high");
    assert_eq!(payloads[0]["to"], "user@example.com");
}

#[tokio::test]
async fn dispatch_modify_changes_payload() {
    let rules = vec![Rule::new(
        "modify-payload",
        Expr::Bool(true),
        RuleAction::Modify {
            changes: serde_json::json!({"priority": "high", "to": "admin@example.com"}),
        },
    )];
    let (gw, captured) = build_capturing_gateway(rules);

    let outcome = gw.dispatch(test_action(), None).await.unwrap();
    assert!(
        matches!(outcome, ActionOutcome::Executed(_)),
        "modify should execute the action"
    );

    let payloads = captured.lock().unwrap();
    assert_eq!(payloads.len(), 1);
    // The original payload had {"to": "user@example.com"}.
    // The merge patch overwrites "to" and adds "priority".
    assert_eq!(payloads[0]["to"], "admin@example.com");
    assert_eq!(payloads[0]["priority"], "high");
}

#[tokio::test]
async fn dispatch_batch_collects_results() {
    let gw = build_gateway(vec![]);

    let actions = vec![test_action(), test_action(), test_action()];
    let results = gw.dispatch_batch(actions, None).await;

    assert_eq!(results.len(), 3);
    for result in &results {
        assert!(result.is_ok());
    }

    let snap = gw.metrics().snapshot();
    assert_eq!(snap.dispatched, 3);
    assert_eq!(snap.executed, 3);
}

/// Regression test for the `buffer_unordered` → `buffered` fix in
/// `dispatch_batch_inner`. Submits a batch where earlier actions
/// take longer to execute than later ones, then asserts every
/// result slot echoes the tag of the action at the same input
/// index. If the stream were still unordered, index 0 (the
/// slowest) would end up last in completion order and land in
/// the wrong slot.
#[tokio::test]
async fn dispatch_batch_preserves_order_under_latency_skew() {
    use tokio::time::sleep;

    struct LatencySkewProvider;

    #[async_trait]
    impl DynProvider for LatencySkewProvider {
        fn name(&self) -> &str {
            "email"
        }
        async fn execute(&self, action: &Action) -> Result<ProviderResponse, ProviderError> {
            let delay_ms = action
                .payload
                .get("delay_ms")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            let tag = action
                .payload
                .get("tag")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_owned();
            sleep(Duration::from_millis(delay_ms)).await;
            Ok(ProviderResponse::success(serde_json::json!({ "tag": tag })))
        }
        async fn health_check(&self) -> Result<(), ProviderError> {
            Ok(())
        }
    }

    let store = Arc::new(MemoryStateStore::new());
    let lock = Arc::new(MemoryDistributedLock::new());
    let gw = GatewayBuilder::new()
        .state(store)
        .lock(lock)
        .provider(Arc::new(LatencySkewProvider))
        .executor_config(ExecutorConfig {
            max_retries: 0,
            execution_timeout: Duration::from_secs(5),
            max_concurrent: 10,
            ..ExecutorConfig::default()
        })
        .build()
        .expect("gateway should build");

    // Delays decrease with index: idx 0 waits 200ms, idx 4 waits 0ms.
    // In completion order the results would be 4, 3, 2, 1, 0.
    // Since BATCH_CONCURRENCY=32 is above our batch size of 5,
    // every action runs concurrently — the skew is the whole
    // point.
    let actions: Vec<Action> = (0..5usize)
        .map(|i| {
            let delay = (4 - i) * 50;
            Action::new(
                "notifications",
                "tenant-1",
                "email",
                "send_email",
                serde_json::json!({
                    "tag": format!("idx-{i}"),
                    "delay_ms": delay,
                }),
            )
        })
        .collect();

    let results = gw.dispatch_batch(actions, None).await;
    assert_eq!(results.len(), 5);
    for (expected_idx, result) in results.iter().enumerate() {
        let outcome = result.as_ref().expect("action should execute");
        let ActionOutcome::Executed(resp) = outcome else {
            panic!("expected Executed, got {outcome:?}");
        };
        let actual_tag = resp.body.get("tag").and_then(serde_json::Value::as_str);
        assert_eq!(
            actual_tag,
            Some(format!("idx-{expected_idx}").as_str()),
            "result at index {expected_idx} carries the wrong tag — \
             batch ordering has regressed"
        );
    }
}

#[tokio::test]
async fn reload_rules_takes_effect() {
    let gw = build_gateway(vec![]);

    // Initially no rules -- action is executed.
    let outcome = gw.dispatch(test_action(), None).await.unwrap();
    assert!(matches!(outcome, ActionOutcome::Executed(_)));

    // Reload with a suppress rule.
    gw.reload_rules(vec![Rule::new(
        "block",
        Expr::Bool(true),
        RuleAction::Suppress,
    )]);

    let outcome = gw.dispatch(test_action(), None).await.unwrap();
    assert!(matches!(outcome, ActionOutcome::Suppressed { .. }));
}

#[tokio::test]
async fn metrics_increment_correctly() {
    let gw = build_gateway(vec![]);

    // Dispatch several actions.
    for _ in 0..5 {
        let _ = gw.dispatch(test_action(), None).await;
    }

    let snap = gw.metrics().snapshot();
    assert_eq!(snap.dispatched, 5);
    assert_eq!(snap.executed, 5);
    assert_eq!(snap.deduplicated, 0);
    assert_eq!(snap.suppressed, 0);
    assert_eq!(snap.rerouted, 0);
    assert_eq!(snap.throttled, 0);
    assert_eq!(snap.failed, 0);
}

// -- Approval tests -------------------------------------------------------

#[tokio::test]
async fn approval_dispatch_returns_pending_with_signed_urls() {
    let gw = build_approval_gateway(
        vec![approval_rule(3600)],
        vec![
            Arc::new(MockProvider::new("payments")),
            Arc::new(MockProvider::new("slack")),
        ],
    );

    let outcome = gw.dispatch(refund_action(), None).await.unwrap();
    match outcome {
        ActionOutcome::PendingApproval {
            approval_id,
            approve_url,
            reject_url,
            notification_sent,
            ..
        } => {
            assert!(!approval_id.is_empty(), "approval_id must be non-empty");
            assert!(
                approve_url.starts_with("https://test.example.com/v1/approvals/"),
                "approve_url should start with external_url prefix"
            );
            assert!(
                reject_url.starts_with("https://test.example.com/v1/approvals/"),
                "reject_url should start with external_url prefix"
            );
            assert!(
                parse_query_param(&approve_url, "sig").is_some(),
                "approve_url must contain sig param"
            );
            assert!(
                parse_query_param(&approve_url, "expires_at").is_some(),
                "approve_url must contain expires_at param"
            );
            assert!(
                parse_query_param(&reject_url, "sig").is_some(),
                "reject_url must contain sig param"
            );
            assert!(
                parse_query_param(&reject_url, "expires_at").is_some(),
                "reject_url must contain expires_at param"
            );
            assert!(
                parse_query_param(&approve_url, "kid").is_some(),
                "approve_url must contain kid param"
            );
            assert!(
                parse_query_param(&reject_url, "kid").is_some(),
                "reject_url must contain kid param"
            );
            assert!(
                notification_sent,
                "notification should be sent successfully"
            );
        }
        other => panic!("expected PendingApproval, got {other:?}"),
    }
}

#[tokio::test]
async fn approval_approve_executes_action() {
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
    let kid = parse_query_param(&approve_url, "kid");

    let result = gw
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
        "approved action should execute, got {result:?}"
    );

    let approvals = gw
        .list_pending_approvals("payments", "tenant-1")
        .await
        .unwrap();
    let record = approvals
        .iter()
        .find(|a| a.token == approval_id)
        .expect("approval record should exist");
    assert_eq!(record.status, "approved");
}

#[tokio::test]
async fn approval_execution_is_audited_with_intent_in_compliance_mode() {
    // The post-approval execution path historically emitted NO audit record
    // at all — an approved, side-effecting action left no durable trail. It
    // now writes a pre-execution intent (compliance, fail-closed) AND an
    // outcome record. Both must appear *from the approval*, distinct from
    // whatever the initial dispatch recorded.
    let records = Arc::new(Mutex::new(Vec::new()));
    let gw = GatewayBuilder::new()
        .state(Arc::new(MemoryStateStore::new()))
        .lock(Arc::new(MemoryDistributedLock::new()))
        .rules(vec![approval_rule(3600)])
        .provider(Arc::new(MockProvider::new("payments")))
        .provider(Arc::new(MockProvider::new("slack")))
        .approval_secret(b"test-secret-key-for-approvals!!")
        .external_url("https://test.example.com")
        .audit(Arc::new(TestAudit {
            fail: false,
            records: Arc::clone(&records),
        }))
        .compliance_config(acteon_core::ComplianceConfig::new(
            acteon_core::ComplianceMode::Soc2,
        ))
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
        .expect("expires_at integer");
    let kid = parse_query_param(&approve_url, "kid");

    // Baseline: everything the initial dispatch recorded. In compliance
    // (sync) mode these writes are awaited, so the count is settled here.
    let after_dispatch = records.lock().unwrap().len();

    let result = gw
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
        "approved action executes, got {result:?}"
    );

    let recs = records.lock().unwrap();
    let from_approval = &recs[after_dispatch..];
    assert!(
        from_approval.iter().any(|r| r.outcome == "pending"),
        "approval path wrote a pre-execution intent record (compliance fail-closed)",
    );
    assert!(
        from_approval.iter().any(|r| r.outcome == "executed"),
        "approval path wrote a durable execution outcome record (previously emitted none)",
    );
}

#[tokio::test]
async fn approval_intent_write_failure_keeps_approval_retryable() {
    // Fail-closed must NOT strand the approval. If the pre-execution intent
    // cannot be persisted in compliance mode, the record must stay "pending"
    // so a retry can still execute — otherwise a transient audit-store
    // outage would permanently brick the approval (it would re-read as
    // "approved" and fail the `status != "pending"` guard on every retry).
    //
    // Two gateways share one state store: a healthy one creates the approval
    // (its own audit is unset, so dispatch is unaffected), and a
    // compliance-mode gateway with a *failing* audit attempts to execute it.
    let store = Arc::new(MemoryStateStore::new()) as Arc<dyn StateStore>;
    let lock = Arc::new(MemoryDistributedLock::new()) as Arc<dyn DistributedLock>;

    let build = |audit: Option<Arc<dyn acteon_audit::AuditStore>>, compliance: bool| {
        let mut b = GatewayBuilder::new()
            .state(Arc::clone(&store))
            .lock(Arc::clone(&lock))
            .rules(vec![approval_rule(3600)])
            .provider(Arc::new(MockProvider::new("payments")))
            .provider(Arc::new(MockProvider::new("slack")))
            .approval_secret(b"test-secret-key-for-approvals!!")
            .external_url("https://test.example.com");
        if let Some(a) = audit {
            b = b.audit(a);
        }
        if compliance {
            b = b.compliance_config(acteon_core::ComplianceConfig::new(
                acteon_core::ComplianceMode::Soc2,
            ));
        }
        b.build().expect("gateway should build")
    };

    // Healthy gateway creates the pending approval.
    let creator = build(None, false);
    let outcome = creator.dispatch(refund_action(), None).await.unwrap();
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
        .expect("expires_at integer");
    let kid = parse_query_param(&approve_url, "kid");

    // Compliance gateway with a failing audit store attempts execution.
    let executor = build(
        Some(Arc::new(TestAudit {
            fail: true,
            records: Arc::new(Mutex::new(Vec::new())),
        })),
        true,
    );
    let err = executor
        .execute_approval(
            "payments",
            "tenant-1",
            &approval_id,
            &sig,
            expires_at,
            kid.as_deref(),
        )
        .await
        .expect_err("intent write failure must fail closed");
    assert!(
        matches!(err, crate::error::GatewayError::AuditWriteFailed(_)),
        "expected AuditWriteFailed, got {err:?}"
    );

    // The crux: the record must remain "pending" (retryable), not stranded
    // as "approved". Before the reorder this read back "approved".
    let rec = executor
        .get_approval_record("payments", "tenant-1", &approval_id)
        .await
        .unwrap()
        .expect("approval record still present");
    assert_eq!(
        rec.status, "pending",
        "approval must stay retryable after an intent-write failure"
    );
}

#[tokio::test]
async fn approval_reject_updates_status() {
    let gw = build_approval_gateway(
        vec![approval_rule(3600)],
        vec![
            Arc::new(MockProvider::new("payments")),
            Arc::new(MockProvider::new("slack")),
        ],
    );

    let outcome = gw.dispatch(refund_action(), None).await.unwrap();
    let (approval_id, reject_url) = match outcome {
        ActionOutcome::PendingApproval {
            approval_id,
            reject_url,
            ..
        } => (approval_id, reject_url),
        other => panic!("expected PendingApproval, got {other:?}"),
    };

    let sig = parse_query_param(&reject_url, "sig").expect("sig param");
    let expires_at: i64 = parse_query_param(&reject_url, "expires_at")
        .expect("expires_at param")
        .parse()
        .expect("expires_at should be an integer");
    let kid = parse_query_param(&reject_url, "kid");

    gw.reject_approval(
        "payments",
        "tenant-1",
        &approval_id,
        &sig,
        expires_at,
        kid.as_deref(),
    )
    .await
    .unwrap();

    let approvals = gw
        .list_pending_approvals("payments", "tenant-1")
        .await
        .unwrap();
    let record = approvals
        .iter()
        .find(|a| a.token == approval_id)
        .expect("approval record should exist");
    assert_eq!(record.status, "rejected");
}
