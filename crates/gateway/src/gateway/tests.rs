use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;

use acteon_core::{Action, ActionOutcome, ProviderResponse};
use acteon_executor::ExecutorConfig;
use acteon_provider::{DynProvider, ProviderError};
use acteon_rules::ir::expr::Expr;
use acteon_rules::ir::rule::{Rule, RuleAction};
use acteon_state_memory::{MemoryDistributedLock, MemoryStateStore};

use crate::builder::GatewayBuilder;

// -- Mock provider --------------------------------------------------------

struct MockProvider {
    provider_name: String,
}

impl MockProvider {
    fn new(name: &str) -> Self {
        Self {
            provider_name: name.to_owned(),
        }
    }
}

#[async_trait]
impl DynProvider for MockProvider {
    fn name(&self) -> &str {
        &self.provider_name
    }

    async fn execute(&self, _action: &Action) -> Result<ProviderResponse, ProviderError> {
        Ok(ProviderResponse::success(serde_json::json!({"ok": true})))
    }

    async fn health_check(&self) -> Result<(), ProviderError> {
        Ok(())
    }
}

// -- Helpers --------------------------------------------------------------

fn test_action() -> Action {
    Action::new(
        "notifications",
        "tenant-1",
        "email",
        "send_email",
        serde_json::json!({"to": "user@example.com"}),
    )
}

fn build_gateway(rules: Vec<Rule>) -> crate::gateway::Gateway {
    let store = Arc::new(MemoryStateStore::new());
    let lock = Arc::new(MemoryDistributedLock::new());

    GatewayBuilder::new()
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
        .expect("gateway should build")
}

// -- Capturing provider ---------------------------------------------------

struct CapturingProvider {
    provider_name: String,
    captured: Arc<Mutex<Vec<serde_json::Value>>>,
}

impl CapturingProvider {
    fn new(name: &str) -> (Self, Arc<Mutex<Vec<serde_json::Value>>>) {
        let captured = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                provider_name: name.to_owned(),
                captured: Arc::clone(&captured),
            },
            captured,
        )
    }
}

#[async_trait]
impl DynProvider for CapturingProvider {
    fn name(&self) -> &str {
        &self.provider_name
    }

    async fn execute(&self, action: &Action) -> Result<ProviderResponse, ProviderError> {
        self.captured.lock().unwrap().push(action.payload.clone());
        Ok(ProviderResponse::success(serde_json::json!({"ok": true})))
    }

    async fn health_check(&self) -> Result<(), ProviderError> {
        Ok(())
    }
}

fn build_capturing_gateway(
    rules: Vec<Rule>,
) -> (crate::gateway::Gateway, Arc<Mutex<Vec<serde_json::Value>>>) {
    let store = Arc::new(MemoryStateStore::new());
    let lock = Arc::new(MemoryDistributedLock::new());
    let (provider, captured) = CapturingProvider::new("email");

    let gw = GatewayBuilder::new()
        .state(store)
        .lock(lock)
        .rules(rules)
        .provider(Arc::new(provider))
        .executor_config(ExecutorConfig {
            max_retries: 0,
            execution_timeout: Duration::from_secs(5),
            max_concurrent: 10,
            ..ExecutorConfig::default()
        })
        .build()
        .expect("gateway should build");
    (gw, captured)
}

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
        let _wrapper = super::DispatchLockGuard(Some(g));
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

// -- Approval test helpers ------------------------------------------------

use acteon_rules::ir::expr::BinaryOp;
use acteon_state::{DistributedLock, StateStore};

struct FailingMockProvider {
    provider_name: String,
}

impl FailingMockProvider {
    fn new(name: &str) -> Self {
        Self {
            provider_name: name.to_owned(),
        }
    }
}

#[async_trait]
impl DynProvider for FailingMockProvider {
    fn name(&self) -> &str {
        &self.provider_name
    }

    async fn execute(&self, _action: &Action) -> Result<ProviderResponse, ProviderError> {
        // Use Connection (retryable) so circuit breaker counts this as
        // a provider health issue.
        Err(ProviderError::Connection("provider down".into()))
    }

    async fn health_check(&self) -> Result<(), ProviderError> {
        Ok(())
    }
}

/// Build a condition expression matching `action.action_type == "process_refund"`.
fn refund_condition() -> Expr {
    Expr::Binary(
        BinaryOp::Eq,
        Box::new(Expr::Field(
            Box::new(Expr::Ident("action".into())),
            "action_type".into(),
        )),
        Box::new(Expr::String("process_refund".into())),
    )
}

fn approval_rule(timeout_seconds: u64) -> Rule {
    Rule::new(
        "approve-refunds",
        refund_condition(),
        RuleAction::RequestApproval {
            notify_provider: "slack".into(),
            timeout_seconds,
            message: Some("Requires approval".into()),
        },
    )
}

fn build_approval_gateway(
    rules: Vec<Rule>,
    providers: Vec<Arc<dyn DynProvider>>,
) -> crate::gateway::Gateway {
    let store = Arc::new(MemoryStateStore::new());
    let lock = Arc::new(MemoryDistributedLock::new());
    build_approval_gateway_with_state(rules, providers, store, lock)
}

fn build_approval_gateway_with_state(
    rules: Vec<Rule>,
    providers: Vec<Arc<dyn DynProvider>>,
    store: Arc<dyn StateStore>,
    lock: Arc<dyn DistributedLock>,
) -> crate::gateway::Gateway {
    let mut builder = GatewayBuilder::new()
        .state(store)
        .lock(lock)
        .rules(rules)
        .approval_secret(b"test-secret-key-for-approvals!!")
        .external_url("https://test.example.com");
    for p in providers {
        builder = builder.provider(p);
    }
    builder.build().expect("gateway should build")
}

fn refund_action() -> Action {
    Action::new(
        "payments",
        "tenant-1",
        "payments",
        "process_refund",
        serde_json::json!({"order_id": "ORD-123", "amount": 99.99}),
    )
}

fn parse_query_param(url: &str, param: &str) -> Option<String> {
    let query = url.split('?').nth(1)?;
    for pair in query.split('&') {
        let mut kv = pair.splitn(2, '=');
        if kv.next()? == param {
            return kv.next().map(String::from);
        }
    }
    None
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

// -- LLM guardrail tests -------------------------------------------------

fn build_gateway_with_llm(
    rules: Vec<Rule>,
    evaluator: Arc<dyn acteon_llm::LlmEvaluator>,
    fail_open: bool,
) -> crate::gateway::Gateway {
    build_gateway_with_llm_policies(rules, evaluator, fail_open, HashMap::new())
}

fn build_gateway_with_llm_policies(
    rules: Vec<Rule>,
    evaluator: Arc<dyn acteon_llm::LlmEvaluator>,
    fail_open: bool,
    llm_policies: HashMap<String, String>,
) -> crate::gateway::Gateway {
    let store = Arc::new(MemoryStateStore::new());
    let lock = Arc::new(MemoryDistributedLock::new());

    GatewayBuilder::new()
        .state(store)
        .lock(lock)
        .rules(rules)
        .provider(Arc::new(MockProvider::new("email")))
        .executor_config(ExecutorConfig {
            max_retries: 0,
            execution_timeout: Duration::from_secs(5),
            max_concurrent: 10,
            ..ExecutorConfig::default()
        })
        .llm_evaluator(evaluator)
        .llm_policy("test policy".to_string())
        .llm_policies(llm_policies)
        .llm_fail_open(fail_open)
        .build()
        .expect("gateway should build")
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

// -- Circuit breaker integration tests ------------------------------------

use crate::circuit_breaker::{CircuitBreakerConfig, CircuitState};

/// Build a gateway with a failing provider and circuit breaker config.
fn build_circuit_breaker_gateway(cb_config: CircuitBreakerConfig) -> crate::gateway::Gateway {
    let store = Arc::new(MemoryStateStore::new());
    let lock = Arc::new(MemoryDistributedLock::new());

    GatewayBuilder::new()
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
        .circuit_breaker(cb_config)
        .build()
        .expect("gateway should build")
}

/// Build a gateway with a failing primary provider and a healthy fallback,
/// where the circuit breaker is configured with a fallback provider.
fn build_circuit_breaker_fallback_gateway(
    cb_config: CircuitBreakerConfig,
) -> crate::gateway::Gateway {
    let store = Arc::new(MemoryStateStore::new());
    let lock = Arc::new(MemoryDistributedLock::new());

    GatewayBuilder::new()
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
        .circuit_breaker_provider("email", cb_config)
        .build()
        .expect("gateway should build")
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

// -- Stream broadcast tests -----------------------------------------------

use acteon_core::stream::StreamEventType;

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

// -- resolve_next_step tests -----------------------------------------------

mod resolve_next_step_tests {
    use std::collections::HashMap;

    use acteon_core::chain::{
        BranchCondition, BranchOperator, ChainConfig, ChainStepConfig, StepResult,
    };
    use chrono::Utc;

    use crate::gateway::Gateway;

    fn make_step_result(success: bool, body: Option<serde_json::Value>) -> StepResult {
        StepResult {
            step_name: "test".into(),
            success,
            response_body: body,
            error: None,
            completed_at: Utc::now(),
            attempt: None,
            started_at: None,
        }
    }

    /// Helper to build the step index map from a config (mirrors the cached
    /// map that `Gateway::build()` pre-computes).
    fn index_map(config: &ChainConfig) -> HashMap<String, usize> {
        config.step_index_map()
    }

    #[test]
    fn linear_chain_returns_next_sequential_index() {
        let config = ChainConfig::new("linear")
            .with_step(ChainStepConfig::new("a", "p", "t", serde_json::json!({})))
            .with_step(ChainStepConfig::new("b", "p", "t", serde_json::json!({})))
            .with_step(ChainStepConfig::new("c", "p", "t", serde_json::json!({})));
        let result = make_step_result(true, None);
        let map = index_map(&config);

        assert_eq!(
            Gateway::resolve_next_step(&config, 0, &result, &map),
            Some(1)
        );
        assert_eq!(
            Gateway::resolve_next_step(&config, 1, &result, &map),
            Some(2)
        );
    }

    #[test]
    fn branch_condition_matches_returns_target_index() {
        let config = ChainConfig::new("branching")
            .with_step(
                ChainStepConfig::new("check", "p", "t", serde_json::json!({})).with_branch(
                    BranchCondition::new(
                        "success",
                        BranchOperator::Eq,
                        Some(serde_json::json!(true)),
                        "handle_success",
                    ),
                ),
            )
            .with_step(ChainStepConfig::new(
                "handle_failure",
                "p",
                "t",
                serde_json::json!({}),
            ))
            .with_step(ChainStepConfig::new(
                "handle_success",
                "p",
                "t",
                serde_json::json!({}),
            ));

        let result = make_step_result(true, None);
        let map = index_map(&config);
        // Branch matches success==true, so target is "handle_success" at index 2.
        assert_eq!(
            Gateway::resolve_next_step(&config, 0, &result, &map),
            Some(2)
        );
    }

    #[test]
    fn multiple_branches_first_match_wins() {
        let config = ChainConfig::new("multi-branch")
            .with_step(
                ChainStepConfig::new("check", "p", "t", serde_json::json!({}))
                    .with_branch(BranchCondition::new(
                        "body.status",
                        BranchOperator::Eq,
                        Some(serde_json::json!("critical")),
                        "escalate",
                    ))
                    .with_branch(BranchCondition::new(
                        "body.status",
                        BranchOperator::Eq,
                        Some(serde_json::json!("warning")),
                        "warn",
                    ))
                    .with_branch(BranchCondition::new(
                        "body.status",
                        BranchOperator::Exists,
                        None,
                        "log",
                    )),
            )
            .with_step(ChainStepConfig::new(
                "escalate",
                "p",
                "t",
                serde_json::json!({}),
            ))
            .with_step(ChainStepConfig::new(
                "warn",
                "p",
                "t",
                serde_json::json!({}),
            ))
            .with_step(ChainStepConfig::new("log", "p", "t", serde_json::json!({})));

        let map = index_map(&config);
        // status is "warning" — first branch (critical) does NOT match,
        // second branch (warning) matches, so target is "warn" at index 2.
        let result = make_step_result(true, Some(serde_json::json!({"status": "warning"})));
        assert_eq!(
            Gateway::resolve_next_step(&config, 0, &result, &map),
            Some(2)
        );

        // status is "info" — no exact match, but "exists" matches, so "log" at index 3.
        let result_info = make_step_result(true, Some(serde_json::json!({"status": "info"})));
        assert_eq!(
            Gateway::resolve_next_step(&config, 0, &result_info, &map),
            Some(3)
        );
    }

    #[test]
    fn no_branch_matches_uses_default_next() {
        let config = ChainConfig::new("default-next")
            .with_step(
                ChainStepConfig::new("check", "p", "t", serde_json::json!({}))
                    .with_branch(BranchCondition::new(
                        "body.status",
                        BranchOperator::Eq,
                        Some(serde_json::json!("critical")),
                        "escalate",
                    ))
                    .with_default_next("fallback"),
            )
            .with_step(ChainStepConfig::new(
                "escalate",
                "p",
                "t",
                serde_json::json!({}),
            ))
            .with_step(ChainStepConfig::new(
                "fallback",
                "p",
                "t",
                serde_json::json!({}),
            ));

        let map = index_map(&config);
        // status is "ok" — branch does not match, so default_next = "fallback" at index 2.
        let result = make_step_result(true, Some(serde_json::json!({"status": "ok"})));
        assert_eq!(
            Gateway::resolve_next_step(&config, 0, &result, &map),
            Some(2)
        );
    }

    #[test]
    fn no_branch_matches_no_default_next_falls_through_to_sequential() {
        let config = ChainConfig::new("no-default")
            .with_step(
                ChainStepConfig::new("check", "p", "t", serde_json::json!({})).with_branch(
                    BranchCondition::new(
                        "body.status",
                        BranchOperator::Eq,
                        Some(serde_json::json!("critical")),
                        "escalate",
                    ),
                ),
            )
            .with_step(ChainStepConfig::new(
                "next_sequential",
                "p",
                "t",
                serde_json::json!({}),
            ))
            .with_step(ChainStepConfig::new(
                "escalate",
                "p",
                "t",
                serde_json::json!({}),
            ));

        let map = index_map(&config);
        // No branch matches and no default_next — falls through to sequential (index 1).
        let result = make_step_result(true, Some(serde_json::json!({"status": "ok"})));
        assert_eq!(
            Gateway::resolve_next_step(&config, 0, &result, &map),
            Some(1)
        );
    }

    #[test]
    fn final_step_no_branches_returns_none() {
        let config = ChainConfig::new("linear")
            .with_step(ChainStepConfig::new("a", "p", "t", serde_json::json!({})))
            .with_step(ChainStepConfig::new("b", "p", "t", serde_json::json!({})));

        let result = make_step_result(true, None);
        let map = index_map(&config);
        // At the last step (index 1), sequential next would be 2 which is out of bounds.
        assert_eq!(Gateway::resolve_next_step(&config, 1, &result, &map), None);
    }

    #[test]
    fn final_step_with_branch_to_earlier_step_returns_target() {
        let config = ChainConfig::new("branch-back")
            .with_step(ChainStepConfig::new(
                "start",
                "p",
                "t",
                serde_json::json!({}),
            ))
            .with_step(
                ChainStepConfig::new("end", "p", "t", serde_json::json!({})).with_branch(
                    BranchCondition::new(
                        "success",
                        BranchOperator::Eq,
                        Some(serde_json::json!(true)),
                        "start",
                    ),
                ),
            );

        let result = make_step_result(true, None);
        let map = index_map(&config);
        // At the last step, branch matches → jumps back to "start" at index 0.
        assert_eq!(
            Gateway::resolve_next_step(&config, 1, &result, &map),
            Some(0)
        );
    }

    #[test]
    fn branch_with_success_true_evaluates_correctly() {
        let config = ChainConfig::new("success-branch")
            .with_step(
                ChainStepConfig::new("check", "p", "t", serde_json::json!({}))
                    .with_branch(BranchCondition::new(
                        "success",
                        BranchOperator::Eq,
                        Some(serde_json::json!(true)),
                        "ok_path",
                    ))
                    .with_branch(BranchCondition::new(
                        "success",
                        BranchOperator::Eq,
                        Some(serde_json::json!(false)),
                        "err_path",
                    )),
            )
            .with_step(ChainStepConfig::new(
                "ok_path",
                "p",
                "t",
                serde_json::json!({}),
            ))
            .with_step(ChainStepConfig::new(
                "err_path",
                "p",
                "t",
                serde_json::json!({}),
            ));

        let map = index_map(&config);
        let success_result = make_step_result(true, None);
        assert_eq!(
            Gateway::resolve_next_step(&config, 0, &success_result, &map),
            Some(1),
            "success=true should route to ok_path"
        );

        let failure_result = make_step_result(false, None);
        assert_eq!(
            Gateway::resolve_next_step(&config, 0, &failure_result, &map),
            Some(2),
            "success=false should route to err_path"
        );
    }

    #[test]
    fn branch_with_body_field_condition_evaluates_correctly() {
        let config = ChainConfig::new("body-branch")
            .with_step(
                ChainStepConfig::new("api_call", "p", "t", serde_json::json!({}))
                    .with_branch(BranchCondition::new(
                        "body.result.code",
                        BranchOperator::Eq,
                        Some(serde_json::json!(200)),
                        "process",
                    ))
                    .with_branch(BranchCondition::new(
                        "body.result.code",
                        BranchOperator::Eq,
                        Some(serde_json::json!(404)),
                        "not_found",
                    ))
                    .with_default_next("error_handler"),
            )
            .with_step(ChainStepConfig::new(
                "process",
                "p",
                "t",
                serde_json::json!({}),
            ))
            .with_step(ChainStepConfig::new(
                "not_found",
                "p",
                "t",
                serde_json::json!({}),
            ))
            .with_step(ChainStepConfig::new(
                "error_handler",
                "p",
                "t",
                serde_json::json!({}),
            ));

        let map = index_map(&config);
        let result_200 = make_step_result(
            true,
            Some(serde_json::json!({"result": {"code": 200, "data": "ok"}})),
        );
        assert_eq!(
            Gateway::resolve_next_step(&config, 0, &result_200, &map),
            Some(1),
            "code 200 should route to process"
        );

        let result_404 = make_step_result(true, Some(serde_json::json!({"result": {"code": 404}})));
        assert_eq!(
            Gateway::resolve_next_step(&config, 0, &result_404, &map),
            Some(2),
            "code 404 should route to not_found"
        );

        let result_500 = make_step_result(true, Some(serde_json::json!({"result": {"code": 500}})));
        assert_eq!(
            Gateway::resolve_next_step(&config, 0, &result_500, &map),
            Some(3),
            "code 500 should fall through to default_next error_handler"
        );
    }

    #[test]
    fn branch_with_gt_operator_routes_to_correct_step() {
        let config = ChainConfig::new("gt-branch")
            .with_step(
                ChainStepConfig::new("check_capacity", "p", "t", serde_json::json!({}))
                    .with_branch(BranchCondition::new(
                        "body.desired_capacity",
                        BranchOperator::Gt,
                        Some(serde_json::json!(10)),
                        "abort",
                    ))
                    .with_default_next("proceed"),
            )
            .with_step(ChainStepConfig::new(
                "proceed",
                "p",
                "t",
                serde_json::json!({}),
            ))
            .with_step(ChainStepConfig::new(
                "abort",
                "p",
                "t",
                serde_json::json!({}),
            ));

        let map = index_map(&config);

        // desired_capacity = 15 > 10 → branch to "abort" (index 2)
        let result_high = make_step_result(true, Some(serde_json::json!({"desired_capacity": 15})));
        assert_eq!(
            Gateway::resolve_next_step(&config, 0, &result_high, &map),
            Some(2),
            "desired_capacity 15 > 10 should route to abort"
        );

        // desired_capacity = 5 <= 10 → no match, default_next "proceed" (index 1)
        let result_low = make_step_result(true, Some(serde_json::json!({"desired_capacity": 5})));
        assert_eq!(
            Gateway::resolve_next_step(&config, 0, &result_low, &map),
            Some(1),
            "desired_capacity 5 <= 10 should fall through to proceed"
        );
    }
}

// -- Quota tests ----------------------------------------------------------

fn make_quota_policy(
    namespace: &str,
    tenant: &str,
    max_actions: u64,
    window: acteon_core::QuotaWindow,
    overage_behavior: acteon_core::OverageBehavior,
    enabled: bool,
) -> acteon_core::QuotaPolicy {
    acteon_core::QuotaPolicy {
        id: uuid::Uuid::new_v4().to_string(),
        namespace: namespace.into(),
        tenant: tenant.into(),
        provider: None,
        principal: None,
        per_principal: false,
        max_actions,
        window,
        overage_behavior,
        enabled,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        description: None,
        labels: HashMap::new(),
    }
}

fn make_quota_policy_for_provider(
    namespace: &str,
    tenant: &str,
    provider: &str,
    max_actions: u64,
    window: acteon_core::QuotaWindow,
    overage_behavior: acteon_core::OverageBehavior,
    enabled: bool,
) -> acteon_core::QuotaPolicy {
    let mut p = make_quota_policy(
        namespace,
        tenant,
        max_actions,
        window,
        overage_behavior,
        enabled,
    );
    p.provider = Some(provider.into());
    p
}

fn make_quota_policy_for_principal(
    namespace: &str,
    tenant: &str,
    principal: &str,
    max_actions: u64,
    window: acteon_core::QuotaWindow,
    overage_behavior: acteon_core::OverageBehavior,
    enabled: bool,
) -> acteon_core::QuotaPolicy {
    let mut p = make_quota_policy(
        namespace,
        tenant,
        max_actions,
        window,
        overage_behavior,
        enabled,
    );
    p.principal = Some(principal.into());
    p
}

fn build_gateway_with_quota(policies: Vec<acteon_core::QuotaPolicy>) -> crate::gateway::Gateway {
    let store = Arc::new(MemoryStateStore::new());
    let lock = Arc::new(MemoryDistributedLock::new());

    GatewayBuilder::new()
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
        .quota_policies(policies)
        .build()
        .expect("gateway should build")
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

// -- Per-provider quota tests (Phase 3) ----------------------------------

fn build_gateway_with_two_providers(
    policies: Vec<acteon_core::QuotaPolicy>,
) -> crate::gateway::Gateway {
    let store = Arc::new(MemoryStateStore::new());
    let lock = Arc::new(MemoryDistributedLock::new());
    GatewayBuilder::new()
        .state(store)
        .lock(lock)
        .rules(vec![])
        .provider(Arc::new(MockProvider::new("email")))
        .provider(Arc::new(MockProvider::new("slack")))
        .executor_config(ExecutorConfig {
            max_retries: 0,
            execution_timeout: Duration::from_secs(5),
            max_concurrent: 10,
            ..ExecutorConfig::default()
        })
        .quota_policies(policies)
        .build()
        .expect("gateway should build")
}

fn action_for_provider(provider: &str) -> Action {
    Action::new(
        "notifications",
        "tenant-1",
        provider,
        "send",
        serde_json::json!({"to": "user@example.com"}),
    )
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

// -- Provider metrics integration test -----------------------------------

/// Provider that succeeds after a delay.
struct SlowProvider {
    name: String,
    delay_ms: u64,
}

impl SlowProvider {
    fn new(name: &str, delay_ms: u64) -> Self {
        Self {
            name: name.to_owned(),
            delay_ms,
        }
    }
}

#[async_trait]
impl DynProvider for SlowProvider {
    fn name(&self) -> &str {
        &self.name
    }

    async fn execute(&self, _action: &Action) -> Result<ProviderResponse, ProviderError> {
        tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
        Ok(ProviderResponse::success(serde_json::json!({"ok": true})))
    }

    async fn health_check(&self) -> Result<(), ProviderError> {
        Ok(())
    }
}

/// Provider that always fails.
struct FailingProvider {
    name: String,
}

impl FailingProvider {
    fn new(name: &str) -> Self {
        Self {
            name: name.to_owned(),
        }
    }
}

#[async_trait]
impl DynProvider for FailingProvider {
    fn name(&self) -> &str {
        &self.name
    }

    async fn execute(&self, _action: &Action) -> Result<ProviderResponse, ProviderError> {
        Err(ProviderError::ExecutionFailed("intentional failure".into()))
    }

    async fn health_check(&self) -> Result<(), ProviderError> {
        Ok(())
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

#[test]
fn templates_for_scope_is_o1() {
    let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let lock = Arc::new(MemoryDistributedLock::new());

    let tpl_a = acteon_core::Template {
        id: "t1".into(),
        name: "welcome".into(),
        namespace: "ns1".into(),
        tenant: "t1".into(),
        content: "Hello {{ name }}".into(),
        description: None,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        labels: HashMap::new(),
    };
    let tpl_b = acteon_core::Template {
        id: "t2".into(),
        name: "farewell".into(),
        namespace: "ns1".into(),
        tenant: "t1".into(),
        content: "Bye {{ name }}".into(),
        description: None,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        labels: HashMap::new(),
    };
    let tpl_other = acteon_core::Template {
        id: "t3".into(),
        name: "other".into(),
        namespace: "ns2".into(),
        tenant: "t2".into(),
        content: "Other".into(),
        description: None,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        labels: HashMap::new(),
    };

    let gw = GatewayBuilder::new()
        .state(store)
        .lock(lock)
        .template(tpl_a)
        .template(tpl_b)
        .template(tpl_other)
        .build()
        .unwrap();

    let scope1 = gw.templates_for_scope("ns1", "t1");
    assert_eq!(scope1.len(), 2);
    assert!(scope1.contains_key("welcome"));
    assert!(scope1.contains_key("farewell"));

    let scope2 = gw.templates_for_scope("ns2", "t2");
    assert_eq!(scope2.len(), 1);
    assert!(scope2.contains_key("other"));

    let empty = gw.templates_for_scope("ns3", "t3");
    assert!(empty.is_empty());
}

#[test]
fn template_exists_check() {
    let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let lock = Arc::new(MemoryDistributedLock::new());

    let tpl = acteon_core::Template {
        id: "t1".into(),
        name: "welcome".into(),
        namespace: "ns".into(),
        tenant: "t".into(),
        content: "Hello".into(),
        description: None,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        labels: HashMap::new(),
    };

    let gw = GatewayBuilder::new()
        .state(store)
        .lock(lock)
        .template(tpl)
        .build()
        .unwrap();

    assert!(gw.template_exists("ns", "t", "welcome"));
    assert!(!gw.template_exists("ns", "t", "nonexistent"));
    assert!(!gw.template_exists("other", "t", "welcome"));
}

#[tokio::test]
async fn sync_templates_from_store_round_trip() {
    let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let lock = Arc::new(MemoryDistributedLock::new());

    // Build a gateway with no templates.
    let gw = GatewayBuilder::new()
        .state(Arc::clone(&store))
        .lock(lock)
        .build()
        .unwrap();

    assert!(gw.templates_for_scope("ns", "t").is_empty());

    // Write a template to the state store (simulating another node's API write).
    let tpl = acteon_core::Template {
        id: "t1".into(),
        name: "synced".into(),
        namespace: "ns".into(),
        tenant: "t".into(),
        content: "{{ greeting }}".into(),
        description: None,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        labels: HashMap::new(),
    };
    let key = acteon_state::StateKey::new(
        "_system",
        "_templates",
        acteon_state::KeyKind::Template,
        "t1",
    );
    let data = serde_json::to_string(&tpl).unwrap();
    store.set(&key, &data, None).await.unwrap();

    // Sync and verify.
    let count = gw.sync_templates_from_store().await.unwrap();
    assert_eq!(count, 1);
    assert!(gw.template_exists("ns", "t", "synced"));
}

// -- Per-principal quota tests ------------------------------------------

fn make_caller(id: &str) -> acteon_core::Caller {
    acteon_core::Caller {
        id: id.to_string(),
        principal: None,
        auth_method: "api_key".to_string(),
    }
}

#[tokio::test]
async fn quota_principal_isolates_callers() {
    // Two principal-scoped policies (alice and bob), each
    // capped at 2. Alice exhausting her budget must not affect
    // bob, and dispatches with no caller never charge either.
    let alice = make_quota_policy_for_principal(
        "notifications",
        "tenant-1",
        "alice",
        2,
        acteon_core::QuotaWindow::Hourly,
        acteon_core::OverageBehavior::Block,
        true,
    );
    let bob = make_quota_policy_for_principal(
        "notifications",
        "tenant-1",
        "bob",
        2,
        acteon_core::QuotaWindow::Hourly,
        acteon_core::OverageBehavior::Block,
        true,
    );
    let gw = build_gateway_with_quota(vec![alice, bob]);

    let alice_caller = make_caller("alice");
    let bob_caller = make_caller("bob");

    // Alice burns through her cap.
    for _ in 0..2 {
        let outcome = gw
            .dispatch(test_action(), Some(&alice_caller))
            .await
            .unwrap();
        assert!(matches!(outcome, ActionOutcome::Executed(_)));
    }
    let blocked = gw
        .dispatch(test_action(), Some(&alice_caller))
        .await
        .unwrap();
    assert!(matches!(blocked, ActionOutcome::QuotaExceeded { .. }));

    // Bob still has his full budget.
    for _ in 0..2 {
        let outcome = gw.dispatch(test_action(), Some(&bob_caller)).await.unwrap();
        assert!(
            matches!(outcome, ActionOutcome::Executed(_)),
            "bob's bucket must be independent of alice's"
        );
    }
    // Unauthenticated dispatches never match a principal-scoped
    // policy, so they sail past both Alice's exhausted bucket
    // and Bob's.
    for _ in 0..5 {
        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(matches!(outcome, ActionOutcome::Executed(_)));
    }
}

#[tokio::test]
async fn quota_dynamic_per_principal_isolates_callers() {
    // A single policy with `per_principal: true`. It matches
    // any authenticated caller and maintains separate buckets.
    let mut policy = make_quota_policy(
        "notifications",
        "tenant-1",
        2,
        acteon_core::QuotaWindow::Hourly,
        acteon_core::OverageBehavior::Block,
        true,
    );
    policy.per_principal = true;
    let gw = build_gateway_with_quota(vec![policy]);

    let alice = make_caller("alice");
    let bob = make_caller("bob");

    // Alice burns her 2 slots.
    for _ in 0..2 {
        let res = gw.dispatch(test_action(), Some(&alice)).await.unwrap();
        assert!(matches!(res, ActionOutcome::Executed(_)));
    }
    let blocked = gw.dispatch(test_action(), Some(&alice)).await.unwrap();
    assert!(matches!(blocked, ActionOutcome::QuotaExceeded { .. }));

    // Bob still has his 2 slots (isolated from Alice even though
    // they share the same policy record).
    for _ in 0..2 {
        let res = gw.dispatch(test_action(), Some(&bob)).await.unwrap();
        assert!(matches!(res, ActionOutcome::Executed(_)));
    }
    let blocked_bob = gw.dispatch(test_action(), Some(&bob)).await.unwrap();
    assert!(matches!(blocked_bob, ActionOutcome::QuotaExceeded { .. }));

    // Anonymous dispatches don't match this policy at all, so they
    // are not capped by it.
    for _ in 0..10 {
        let res = gw.dispatch(test_action(), None).await.unwrap();
        assert!(matches!(res, ActionOutcome::Executed(_)));
    }
}

#[tokio::test]
async fn quota_principal_layers_on_top_of_tenant_cap() {
    // A tenant-wide cap of 10 plus a per-principal cap of 2
    // for alice. Alice gets blocked at 2 even though the
    // tenant cap is far from exhausted; bob can keep going
    // until the tenant cap hits.
    let tenant_cap = make_quota_policy(
        "notifications",
        "tenant-1",
        10,
        acteon_core::QuotaWindow::Hourly,
        acteon_core::OverageBehavior::Block,
        true,
    );
    let alice_cap = make_quota_policy_for_principal(
        "notifications",
        "tenant-1",
        "alice",
        2,
        acteon_core::QuotaWindow::Hourly,
        acteon_core::OverageBehavior::Block,
        true,
    );
    let gw = build_gateway_with_quota(vec![tenant_cap, alice_cap]);

    let alice = make_caller("alice");
    let bob = make_caller("bob");

    // Alice: 2 succeed, 3rd blocked by her per-principal cap.
    for _ in 0..2 {
        let outcome = gw.dispatch(test_action(), Some(&alice)).await.unwrap();
        assert!(matches!(outcome, ActionOutcome::Executed(_)));
    }
    let blocked = gw.dispatch(test_action(), Some(&alice)).await.unwrap();
    assert!(
        matches!(blocked, ActionOutcome::QuotaExceeded { .. }),
        "alice should be blocked by her own per-principal cap before the tenant cap"
    );

    // Bob can fill the rest of the tenant budget (2 already
    // consumed by alice, so 8 more dispatches fit).
    for _ in 0..8 {
        let outcome = gw.dispatch(test_action(), Some(&bob)).await.unwrap();
        assert!(matches!(outcome, ActionOutcome::Executed(_)));
    }
    let tenant_blocked = gw.dispatch(test_action(), Some(&bob)).await.unwrap();
    assert!(
        matches!(tenant_blocked, ActionOutcome::QuotaExceeded { .. }),
        "11th dispatch should trip the tenant-wide cap"
    );
}

// -- Compliance two-phase (intent) audit ----------------------------------

/// Audit store for compliance tests: collects every record, or fails
/// every write when `fail` is set.
struct TestAudit {
    fail: bool,
    records: Arc<Mutex<Vec<acteon_audit::AuditRecord>>>,
}

#[async_trait]
impl acteon_audit::AuditStore for TestAudit {
    async fn record(
        &self,
        entry: acteon_audit::AuditRecord,
    ) -> Result<(), acteon_audit::AuditError> {
        if self.fail {
            return Err(acteon_audit::AuditError::Storage(
                "synthetic failure".into(),
            ));
        }
        self.records.lock().unwrap().push(entry);
        Ok(())
    }
    async fn get_by_action_id(
        &self,
        _: &str,
    ) -> Result<Option<acteon_audit::AuditRecord>, acteon_audit::AuditError> {
        Ok(None)
    }
    async fn get_by_id(
        &self,
        _: &str,
    ) -> Result<Option<acteon_audit::AuditRecord>, acteon_audit::AuditError> {
        Ok(None)
    }
    async fn query(
        &self,
        _: &acteon_audit::AuditQuery,
    ) -> Result<acteon_audit::AuditPage, acteon_audit::AuditError> {
        Ok(acteon_audit::AuditPage {
            records: Vec::new(),
            total: Some(0),
            limit: 0,
            offset: 0,
            next_cursor: None,
        })
    }
    async fn cleanup_expired(&self) -> Result<u64, acteon_audit::AuditError> {
        Ok(0)
    }
}

/// Build a gateway with a `CapturingProvider` (so we can assert whether
/// the provider was actually invoked), the given audit store, and an
/// optional compliance config. Returns the gateway and the provider's
/// captured-payloads handle.
fn build_compliance_gateway(
    audit: Arc<dyn acteon_audit::AuditStore>,
    compliance: Option<acteon_core::ComplianceConfig>,
) -> (crate::gateway::Gateway, Arc<Mutex<Vec<serde_json::Value>>>) {
    let (provider, captured) = CapturingProvider::new("email");
    let mut builder = GatewayBuilder::new()
        .state(Arc::new(MemoryStateStore::new()))
        .lock(Arc::new(MemoryDistributedLock::new()))
        .rules(vec![])
        .provider(Arc::new(provider))
        .audit(audit)
        .executor_config(ExecutorConfig {
            max_retries: 0,
            execution_timeout: Duration::from_secs(5),
            max_concurrent: 10,
            ..ExecutorConfig::default()
        });
    if let Some(c) = compliance {
        builder = builder.compliance_config(c);
    }
    (builder.build().expect("gateway should build"), captured)
}

#[tokio::test]
async fn compliance_intent_write_failure_aborts_before_execution() {
    // The whole point: in compliance mode, if the pre-execution intent
    // record can't be persisted, the dispatch fails closed BEFORE the
    // provider runs — no side effect, so nothing unaudited or duplicated.
    let records = Arc::new(Mutex::new(Vec::new()));
    let (gw, captured) = build_compliance_gateway(
        Arc::new(TestAudit {
            fail: true,
            records,
        }),
        Some(acteon_core::ComplianceConfig::new(
            acteon_core::ComplianceMode::Soc2,
        )),
    );
    let err = gw
        .dispatch(test_action(), None)
        .await
        .expect_err("intent audit failure must fail dispatch closed");
    assert!(
        matches!(err, crate::error::GatewayError::AuditWriteFailed(_)),
        "expected AuditWriteFailed, got {err:?}",
    );
    assert!(
        captured.lock().unwrap().is_empty(),
        "provider must NOT be invoked when the intent audit write fails",
    );
}

#[tokio::test]
async fn compliance_happy_path_writes_intent_then_outcome() {
    // Healthy audit in compliance mode: the provider runs and BOTH a
    // pending intent record and the outcome record are persisted.
    let records = Arc::new(Mutex::new(Vec::new()));
    let (gw, captured) = build_compliance_gateway(
        Arc::new(TestAudit {
            fail: false,
            records: Arc::clone(&records),
        }),
        Some(acteon_core::ComplianceConfig::new(
            acteon_core::ComplianceMode::Soc2,
        )),
    );
    let outcome = gw.dispatch(test_action(), None).await.unwrap();
    assert!(matches!(outcome, ActionOutcome::Executed(_)));
    assert_eq!(captured.lock().unwrap().len(), 1, "provider invoked once");
    let recs = records.lock().unwrap();
    assert_eq!(recs.len(), 2, "one intent + one outcome record");
    assert_eq!(recs[0].outcome, "pending", "first record is the intent");
    assert_ne!(recs[1].outcome, "pending", "second record is the outcome");
    // Both records share the action id; the intent id is derived from it.
    assert_eq!(recs[0].action_id, recs[1].action_id);
}

#[tokio::test]
async fn non_compliance_audit_failure_does_not_fail_dispatch() {
    // Without compliance there is no intent record and audit writes are
    // fire-and-forget — a failing store must NOT fail the dispatch, and
    // the provider still runs (unchanged behavior).
    let records = Arc::new(Mutex::new(Vec::new()));
    let (gw, captured) = build_compliance_gateway(
        Arc::new(TestAudit {
            fail: true,
            records,
        }),
        None,
    );
    let outcome = gw.dispatch(test_action(), None).await;
    assert!(
        outcome.is_ok(),
        "fire-and-forget audit must not fail dispatch: {outcome:?}",
    );
    assert_eq!(
        captured.lock().unwrap().len(),
        1,
        "provider runs normally without compliance",
    );
}

// -- advance_chain bounds check (definition shrunk mid-flight) ------------

#[test]
fn resolve_next_step_out_of_bounds_is_none_not_panic() {
    use acteon_core::{ChainConfig, ChainStepConfig, StepResult};
    use chrono::Utc;

    let config = ChainConfig::new("c").with_step(ChainStepConfig::new(
        "s0",
        "email",
        "send",
        serde_json::json!({}),
    ));
    let result = StepResult::new("s0", true, None, None, Utc::now());
    // A step index past the (1-step) definition must yield None, never panic.
    let next = crate::gateway::Gateway::resolve_next_step(&config, 5, &result, &HashMap::new());
    assert_eq!(next, None);
}

#[tokio::test]
async fn advance_chain_fails_closed_when_definition_shrinks() {
    use acteon_core::{ChainConfig, ChainState, ChainStatus, ChainStepConfig};
    use acteon_state::{KeyKind, StateKey};
    use chrono::Utc;

    let gw = build_gateway(vec![]);
    let step = |n: &str| ChainStepConfig::new(n, "email", "send_email", serde_json::json!({}));

    // Register a 2-step definition, then seed a chain mid-flight at step 1.
    gw.set_chain_config(
        ChainConfig::new("shrink-test")
            .with_step(step("s0"))
            .with_step(step("s1")),
    )
    .expect("2-step config is valid");

    let now = Utc::now();
    let chain_state = ChainState {
        state_version: None,
        history_retention: None,
        chain_id: "c1".into(),
        chain_name: "shrink-test".into(),
        origin_action: test_action(),
        current_step: 1,
        total_steps: 2,
        status: ChainStatus::Running,
        terminal_outcome: None,
        step_results: vec![None, None],
        started_at: now,
        updated_at: now,
        expires_at: None,
        namespace: "notifications".into(),
        tenant: "tenant-1".into(),
        cancel_reason: None,
        cancelled_by: None,
        cancellation_handoff: None,
        execution_path: Vec::new(),
        parent_chain_id: None,
        parent_step_index: None,
        child_chain_ids: Vec::new(),
        task_id: None,
        parallel_state: None,
        parallel_sub_results: HashMap::new(),
        step_attempts: Vec::new(),
        step_history: Vec::new(),
        caller: None,
        chain_version: 1,
        config_snapshot: None,
        dispatch_receipt_id: None,
        search_attributes: Default::default(),
        wait_state: None,
    };
    let key = StateKey::new("notifications", "tenant-1", KeyKind::Chain, "c1");
    gw.state_store()
        .set(&key, &serde_json::to_string(&chain_state).unwrap(), None)
        .await
        .unwrap();

    // Now SHRINK the definition to 1 step, so the persisted current_step
    // (1) indexes the new config out of bounds.
    gw.set_chain_config(ChainConfig::new("shrink-test").with_step(step("s0")))
        .expect("1-step config is valid");

    // Must NOT panic — the chain settles as Failed instead.
    gw.advance_chain("notifications", "tenant-1", "c1")
        .await
        .expect("advance_chain handles the shrunk definition gracefully");

    let raw = gw.state_store().get(&key).await.unwrap().unwrap();
    let reloaded: ChainState = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        reloaded.status,
        ChainStatus::Failed,
        "chain must fail closed when its definition shrank below current_step",
    );
}

#[tokio::test]
async fn advance_chain_fails_closed_when_definition_grows() {
    use acteon_core::{ChainConfig, ChainState, ChainStatus, ChainStepConfig};
    use acteon_state::{KeyKind, StateKey};
    use chrono::Utc;

    let gw = build_gateway(vec![]);
    let step = |n: &str| ChainStepConfig::new(n, "email", "send_email", serde_json::json!({}));

    // A 2-step chain that has run past its original last step: current_step
    // is 2, and the per-step vectors are sized to the original 2.
    gw.set_chain_config(
        ChainConfig::new("grow-test")
            .with_step(step("s0"))
            .with_step(step("s1")),
    )
    .expect("2-step config is valid");

    let now = Utc::now();
    let chain_state = ChainState {
        state_version: None,
        history_retention: None,
        chain_id: "g1".into(),
        chain_name: "grow-test".into(),
        origin_action: test_action(),
        current_step: 2,
        total_steps: 2,
        status: ChainStatus::Running,
        terminal_outcome: None,
        step_results: vec![None, None],
        started_at: now,
        updated_at: now,
        expires_at: None,
        namespace: "notifications".into(),
        tenant: "tenant-1".into(),
        cancel_reason: None,
        cancelled_by: None,
        cancellation_handoff: None,
        execution_path: Vec::new(),
        parent_chain_id: None,
        parent_step_index: None,
        child_chain_ids: Vec::new(),
        task_id: None,
        parallel_state: None,
        parallel_sub_results: HashMap::new(),
        step_attempts: vec![0, 0],
        step_history: vec![Vec::new(), Vec::new()],
        caller: None,
        chain_version: 1,
        config_snapshot: None,
        dispatch_receipt_id: None,
        search_attributes: Default::default(),
        wait_state: None,
    };
    let key = StateKey::new("notifications", "tenant-1", KeyKind::Chain, "g1");
    gw.state_store()
        .set(&key, &serde_json::to_string(&chain_state).unwrap(), None)
        .await
        .unwrap();

    // GROW the definition to 4 steps. current_step (2) is now < config len
    // (4) — so it passes the shrink guard — but >= step_results.len() (2):
    // indexing step_results[2] would panic. It must fail closed instead.
    gw.set_chain_config(
        ChainConfig::new("grow-test")
            .with_step(step("s0"))
            .with_step(step("s1"))
            .with_step(step("s2"))
            .with_step(step("s3")),
    )
    .expect("4-step config is valid");

    gw.advance_chain("notifications", "tenant-1", "g1")
        .await
        .expect("advance_chain handles the grown definition without panicking");

    let raw = gw.state_store().get(&key).await.unwrap().unwrap();
    let reloaded: ChainState = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        reloaded.status,
        ChainStatus::Failed,
        "chain must fail closed when its definition grew beyond its per-step vectors",
    );
}

#[tokio::test]
async fn build_chain_dag_tolerates_grown_definition() {
    use acteon_core::{ChainConfig, ChainState, ChainStatus, ChainStepConfig};
    use chrono::Utc;

    // The public GET /v1/chains/{id}/dag endpoint reaches build_chain_dag,
    // which iterates the (possibly grown) config while indexing the chain's
    // original-sized step_results. A grown definition must not panic it.
    let gw = build_gateway(vec![]);
    let step = |n: &str| ChainStepConfig::new(n, "email", "send_email", serde_json::json!({}));
    gw.set_chain_config(
        ChainConfig::new("dag-grow")
            .with_step(step("s0"))
            .with_step(step("s1"))
            .with_step(step("s2")),
    )
    .expect("3-step config is valid");

    let now = Utc::now();
    let chain_state = ChainState {
        state_version: None,
        history_retention: None,
        chain_id: "d1".into(),
        chain_name: "dag-grow".into(),
        origin_action: test_action(),
        current_step: 0,
        total_steps: 1,
        status: ChainStatus::Running,
        terminal_outcome: None,
        step_results: vec![None], // sized to 1, config now has 3 steps
        started_at: now,
        updated_at: now,
        expires_at: None,
        namespace: "notifications".into(),
        tenant: "tenant-1".into(),
        cancel_reason: None,
        cancelled_by: None,
        cancellation_handoff: None,
        execution_path: Vec::new(),
        parent_chain_id: None,
        parent_step_index: None,
        child_chain_ids: Vec::new(),
        task_id: None,
        parallel_state: None,
        parallel_sub_results: HashMap::new(),
        step_attempts: vec![0],
        step_history: vec![Vec::new()],
        caller: None,
        chain_version: 1,
        config_snapshot: None,
        dispatch_receipt_id: None,
        search_attributes: Default::default(),
        wait_state: None,
    };

    let dag = gw
        .build_chain_dag("dag-grow", Some(&chain_state), 0)
        .await
        .expect("DAG builds without panicking on a grown definition");
    assert!(
        dag.nodes.len() >= 3,
        "all config steps should appear as DAG nodes, got {}",
        dag.nodes.len(),
    );
}

// -- Compliance two-phase on the chain step path -------------------------

fn seed_single_step_chain(
    gw: &crate::gateway::Gateway,
    chain_id: &str,
    caller: Option<acteon_core::Caller>,
) -> impl std::future::Future<Output = ()> {
    use acteon_core::{ChainConfig, ChainState, ChainStatus, ChainStepConfig};
    use acteon_state::{KeyKind, StateKey};
    use chrono::Utc;

    gw.set_chain_config(
        ChainConfig::new("compliance-chain").with_step(ChainStepConfig::new(
            "s0",
            "email",
            "send_email",
            serde_json::json!({}),
        )),
    )
    .expect("1-step config is valid");

    let now = Utc::now();
    let chain_state = ChainState {
        state_version: None,
        history_retention: None,
        chain_id: chain_id.to_owned(),
        chain_name: "compliance-chain".into(),
        origin_action: test_action(),
        current_step: 0,
        total_steps: 1,
        status: ChainStatus::Running,
        terminal_outcome: None,
        step_results: vec![None],
        started_at: now,
        updated_at: now,
        expires_at: None,
        namespace: "notifications".into(),
        tenant: "tenant-1".into(),
        cancel_reason: None,
        cancelled_by: None,
        cancellation_handoff: None,
        execution_path: Vec::new(),
        parent_chain_id: None,
        parent_step_index: None,
        child_chain_ids: Vec::new(),
        task_id: None,
        parallel_state: None,
        parallel_sub_results: HashMap::new(),
        step_attempts: vec![0],
        step_history: Vec::new(),
        caller,
        chain_version: 1,
        config_snapshot: None,
        dispatch_receipt_id: None,
        search_attributes: Default::default(),
        wait_state: None,
    };
    let key = StateKey::new("notifications", "tenant-1", KeyKind::Chain, chain_id);
    let store = gw.state_store();
    let json = serde_json::to_string(&chain_state).unwrap();
    async move {
        store.set(&key, &json, None).await.unwrap();
    }
}

#[tokio::test]
async fn compliance_chain_step_intent_failure_aborts_before_execution() {
    // In compliance mode, if a chain step's pre-execution intent record
    // can't be persisted, the step fails closed BEFORE the provider runs.
    let records = Arc::new(Mutex::new(Vec::new()));
    let (gw, captured) = build_compliance_gateway(
        Arc::new(TestAudit {
            fail: true,
            records,
        }),
        Some(acteon_core::ComplianceConfig::new(
            acteon_core::ComplianceMode::Soc2,
        )),
    );
    seed_single_step_chain(&gw, "cc1", None).await;

    let err = gw
        .advance_chain("notifications", "tenant-1", "cc1")
        .await
        .expect_err("chain step intent audit failure must fail closed");
    assert!(
        matches!(err, crate::error::GatewayError::AuditWriteFailed(_)),
        "expected AuditWriteFailed, got {err:?}",
    );
    assert!(
        captured.lock().unwrap().is_empty(),
        "provider must NOT be invoked when the chain-step intent write fails",
    );
}

#[tokio::test]
async fn compliance_chain_step_writes_intent_then_executes() {
    // Healthy audit in compliance mode: the chain step runs and a pending
    // intent record is durably written before the provider is invoked.
    let records = Arc::new(Mutex::new(Vec::new()));
    let (gw, captured) = build_compliance_gateway(
        Arc::new(TestAudit {
            fail: false,
            records: Arc::clone(&records),
        }),
        Some(acteon_core::ComplianceConfig::new(
            acteon_core::ComplianceMode::Soc2,
        )),
    );
    seed_single_step_chain(&gw, "cc2", None).await;

    gw.advance_chain("notifications", "tenant-1", "cc2")
        .await
        .expect("advance_chain succeeds with a healthy audit store");

    assert_eq!(
        captured.lock().unwrap().len(),
        1,
        "provider invoked once for the single chain step",
    );
    assert!(
        records
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.outcome == "pending"),
        "a pending intent record must be written before the step executes",
    );
}

#[tokio::test]
async fn compliance_chain_audit_records_are_durable() {
    // In compliance mode the chain step + terminal audit writes are routed
    // through the sync-aware `emit_audit_record`, so they are AWAITED
    // (durable) rather than best-effort spawned — present synchronously
    // after `advance_chain` returns.
    let records = Arc::new(Mutex::new(Vec::new()));
    let (gw, captured) = build_compliance_gateway(
        Arc::new(TestAudit {
            fail: false,
            records: Arc::clone(&records),
        }),
        Some(acteon_core::ComplianceConfig::new(
            acteon_core::ComplianceMode::Soc2,
        )),
    );
    seed_single_step_chain(&gw, "cc3", None).await;

    gw.advance_chain("notifications", "tenant-1", "cc3")
        .await
        .expect("advance_chain succeeds with a healthy audit store");

    assert_eq!(captured.lock().unwrap().len(), 1, "provider ran once");
    let recs = records.lock().unwrap();
    assert!(
        recs.iter().any(|r| r.outcome == "pending"),
        "pre-execution intent record present",
    );
    // The step outcome record and the terminal summary record both carry
    // verdict "chain" and are non-pending — both must be present durably.
    let chain_records = recs.iter().filter(|r| r.verdict == "chain").count();
    assert!(
        chain_records >= 2,
        "step + terminal chain audit records must be durable; got {chain_records}",
    );
}

#[tokio::test]
async fn compliance_chain_audit_carries_caller_identity() {
    // Chain audit records previously left caller_id/auth_method empty. The
    // initiating caller is now stored on ChainState and stamped onto every
    // chain audit record: the pre-execution intent, the per-step outcome,
    // and the terminal summary.
    let records = Arc::new(Mutex::new(Vec::new()));
    let (gw, _captured) = build_compliance_gateway(
        Arc::new(TestAudit {
            fail: false,
            records: Arc::clone(&records),
        }),
        Some(acteon_core::ComplianceConfig::new(
            acteon_core::ComplianceMode::Soc2,
        )),
    );
    seed_single_step_chain(&gw, "cc-caller", Some(make_caller("alice@corp"))).await;

    gw.advance_chain("notifications", "tenant-1", "cc-caller")
        .await
        .expect("advance_chain succeeds");

    let recs = records.lock().unwrap();
    let chain_recs: Vec<_> = recs
        .iter()
        .filter(|r| r.chain_id.as_deref() == Some("cc-caller"))
        .collect();
    assert!(
        chain_recs.len() >= 3,
        "intent + step + terminal records present; got {}",
        chain_recs.len(),
    );
    assert!(
        chain_recs
            .iter()
            .all(|r| r.caller_id == "alice@corp" && r.auth_method == "api_key"),
        "every chain audit record must attribute the originating caller; got {:?}",
        chain_recs
            .iter()
            .map(|r| (r.caller_id.clone(), r.auth_method.clone()))
            .collect::<Vec<_>>(),
    );
}

#[tokio::test]
async fn compliance_parallel_substep_intent_failure_fails_group_closed_for_retry() {
    use acteon_core::chain::{
        ChainConfig, ChainState, ChainStatus, ChainStepConfig, ParallelFailurePolicy,
        ParallelJoinPolicy, ParallelStepGroup,
    };
    use acteon_state::{KeyKind, StateKey};
    use chrono::Utc;

    // Compliance mode + a failing audit store on a PARALLEL step: the
    // pre-pass aborts the whole group before ANY sub-step provider runs,
    // and the chain is left re-armed (not terminally failed) for retry —
    // symmetric with the sequential path, never a silently-dropped side
    // effect.
    let records = Arc::new(Mutex::new(Vec::new()));
    let (gw, captured) = build_compliance_gateway(
        Arc::new(TestAudit {
            fail: true,
            records,
        }),
        Some(acteon_core::ComplianceConfig::new(
            acteon_core::ComplianceMode::Soc2,
        )),
    );

    let group = ParallelStepGroup {
        steps: vec![
            ChainStepConfig::new("sub-a", "email", "send_email", serde_json::json!({})),
            ChainStepConfig::new("sub-b", "email", "send_email", serde_json::json!({})),
        ],
        join: ParallelJoinPolicy::All,
        on_failure: ParallelFailurePolicy::FailFast,
        timeout_seconds: None,
        max_concurrency: None,
    };
    gw.set_chain_config(
        ChainConfig::new("compliance-parallel")
            .with_step(ChainStepConfig::new_parallel("p0", group)),
    )
    .expect("parallel config is valid");

    let now = Utc::now();
    let chain_state = ChainState {
        state_version: None,
        history_retention: None,
        chain_id: "cp1".into(),
        chain_name: "compliance-parallel".into(),
        origin_action: test_action(),
        current_step: 0,
        total_steps: 1,
        status: ChainStatus::Running,
        terminal_outcome: None,
        step_results: vec![None],
        started_at: now,
        updated_at: now,
        expires_at: None,
        namespace: "notifications".into(),
        tenant: "tenant-1".into(),
        cancel_reason: None,
        cancelled_by: None,
        cancellation_handoff: None,
        execution_path: Vec::new(),
        parent_chain_id: None,
        parent_step_index: None,
        child_chain_ids: Vec::new(),
        task_id: None,
        parallel_state: None,
        parallel_sub_results: HashMap::new(),
        step_attempts: vec![0],
        step_history: Vec::new(),
        caller: None,
        chain_version: 1,
        config_snapshot: None,
        dispatch_receipt_id: None,
        search_attributes: Default::default(),
        wait_state: None,
    };
    let key = StateKey::new("notifications", "tenant-1", KeyKind::Chain, "cp1");
    gw.state_store()
        .set(&key, &serde_json::to_string(&chain_state).unwrap(), None)
        .await
        .unwrap();

    let err = gw
        .advance_chain("notifications", "tenant-1", "cp1")
        .await
        .expect_err("parallel intent failure must fail the group closed");
    assert!(
        matches!(err, crate::error::GatewayError::AuditWriteFailed(_)),
        "expected AuditWriteFailed, got {err:?}",
    );
    assert!(
        captured.lock().unwrap().is_empty(),
        "no sub-step provider may run when the group's intent write fails",
    );

    // The chain must NOT be terminally failed — it stays waiting so the
    // whole group is retried once the audit store recovers.
    let raw = gw.state_store().get(&key).await.unwrap().unwrap();
    let reloaded: ChainState = serde_json::from_str(&raw).unwrap();
    assert_ne!(
        reloaded.status,
        ChainStatus::Failed,
        "a transient audit outage must not terminally fail the chain",
    );
    assert!(
        reloaded.parallel_sub_results.is_empty(),
        "no sub-step may be recorded when the group failed closed",
    );
}
