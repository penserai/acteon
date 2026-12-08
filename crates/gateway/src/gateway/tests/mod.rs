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

// -- Stream broadcast tests -----------------------------------------------

use acteon_core::stream::StreamEventType;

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

// -- Per-principal quota tests ------------------------------------------

fn make_caller(id: &str) -> acteon_core::Caller {
    acteon_core::Caller {
        id: id.to_string(),
        principal: None,
        auth_method: "api_key".to_string(),
    }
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

mod approvals_and_dry_run;
mod chains;
mod circuit_breaker_and_scheduling;
mod dispatch;
mod quotas_and_metrics;
