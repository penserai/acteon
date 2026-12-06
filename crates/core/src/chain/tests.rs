use super::*;

#[test]
fn chain_config_builder() {
    let config = ChainConfig::new("my-chain")
        .with_step(ChainStepConfig::new(
            "step1",
            "provider-a",
            "do_thing",
            serde_json::json!({"key": "value"}),
        ))
        .with_step(
            ChainStepConfig::new("step2", "provider-b", "do_other", serde_json::json!({}))
                .with_on_failure(StepFailurePolicy::Skip),
        )
        .with_on_failure(ChainFailurePolicy::AbortNoDlq)
        .with_timeout(300);

    assert_eq!(config.name, "my-chain");
    assert_eq!(config.steps.len(), 2);
    assert_eq!(config.steps[0].name, "step1");
    assert_eq!(config.steps[1].on_failure, Some(StepFailurePolicy::Skip));
    assert_eq!(config.on_failure, ChainFailurePolicy::AbortNoDlq);
    assert_eq!(config.timeout_seconds, Some(300));
}

#[test]
fn default_failure_policy_is_abort() {
    assert_eq!(ChainFailurePolicy::default(), ChainFailurePolicy::Abort);
}

#[test]
fn chain_config_serde_roundtrip() {
    let config = ChainConfig::new("test-chain")
        .with_step(ChainStepConfig::new(
            "search",
            "search-api",
            "web_search",
            serde_json::json!({"query": "{{origin.payload.query}}"}),
        ))
        .with_timeout(120);

    let json = serde_json::to_string(&config).unwrap();
    let back: ChainConfig = serde_json::from_str(&json).unwrap();
    assert_eq!(back.name, "test-chain");
    assert_eq!(back.steps.len(), 1);
    assert_eq!(back.timeout_seconds, Some(120));
}

#[test]
fn chain_status_serde_roundtrip() {
    let statuses = vec![
        ChainStatus::Running,
        ChainStatus::Completed,
        ChainStatus::Failed,
        ChainStatus::Cancelled,
        ChainStatus::TimedOut,
        ChainStatus::WaitingSubChain,
        ChainStatus::WaitingParallel,
    ];
    for status in &statuses {
        let json = serde_json::to_string(status).unwrap();
        let back: ChainStatus = serde_json::from_str(&json).unwrap();
        assert_eq!(&back, status);
    }
}

#[test]
fn chain_failure_policy_serde_roundtrip() {
    let policies = vec![ChainFailurePolicy::Abort, ChainFailurePolicy::AbortNoDlq];
    for policy in &policies {
        let json = serde_json::to_string(policy).unwrap();
        let back: ChainFailurePolicy = serde_json::from_str(&json).unwrap();
        assert_eq!(&back, policy);
    }
}

#[test]
fn step_failure_policy_serde_roundtrip() {
    let policies = vec![
        StepFailurePolicy::Abort,
        StepFailurePolicy::Skip,
        StepFailurePolicy::Dlq,
    ];
    for policy in &policies {
        let json = serde_json::to_string(policy).unwrap();
        let back: StepFailurePolicy = serde_json::from_str(&json).unwrap();
        assert_eq!(&back, policy);
    }
}

#[test]
fn branch_condition_evaluate_success_eq() {
    let cond = BranchCondition::new(
        "success",
        BranchOperator::Eq,
        Some(serde_json::Value::Bool(true)),
        "next-step",
    );
    let result = StepResult {
        step_name: "check".into(),
        success: true,
        response_body: None,
        error: None,
        completed_at: Utc::now(),
        attempt: None,
        started_at: None,
    };
    assert!(cond.evaluate(&result));
}

#[test]
fn branch_condition_evaluate_body_field() {
    let cond = BranchCondition::new(
        "body.status",
        BranchOperator::Eq,
        Some(serde_json::json!("critical")),
        "escalate",
    );
    let result = StepResult {
        step_name: "check".into(),
        success: true,
        response_body: Some(serde_json::json!({"status": "critical", "count": 5})),
        error: None,
        completed_at: Utc::now(),
        attempt: None,
        started_at: None,
    };
    assert!(cond.evaluate(&result));
}

#[test]
fn branch_condition_evaluate_neq() {
    let cond = BranchCondition::new(
        "body.level",
        BranchOperator::Neq,
        Some(serde_json::json!("info")),
        "alert",
    );
    let result = StepResult {
        step_name: "check".into(),
        success: true,
        response_body: Some(serde_json::json!({"level": "error"})),
        error: None,
        completed_at: Utc::now(),
        attempt: None,
        started_at: None,
    };
    assert!(cond.evaluate(&result));
}

#[test]
fn branch_condition_evaluate_contains() {
    let cond = BranchCondition::new(
        "body.message",
        BranchOperator::Contains,
        Some(serde_json::json!("timeout")),
        "retry",
    );
    let result = StepResult {
        step_name: "call".into(),
        success: false,
        response_body: Some(serde_json::json!({"message": "connection timeout after 30s"})),
        error: None,
        completed_at: Utc::now(),
        attempt: None,
        started_at: None,
    };
    assert!(cond.evaluate(&result));
}

#[test]
fn branch_condition_evaluate_exists() {
    let cond = BranchCondition::new("body.data", BranchOperator::Exists, None, "process");
    let result = StepResult {
        step_name: "fetch".into(),
        success: true,
        response_body: Some(serde_json::json!({"data": [1, 2, 3]})),
        error: None,
        completed_at: Utc::now(),
        attempt: None,
        started_at: None,
    };
    assert!(cond.evaluate(&result));

    let result_no_data = StepResult {
        step_name: "fetch".into(),
        success: true,
        response_body: Some(serde_json::json!({"other": true})),
        error: None,
        completed_at: Utc::now(),
        attempt: None,
        started_at: None,
    };
    assert!(!cond.evaluate(&result_no_data));
}

#[test]
fn branch_condition_missing_field_returns_null() {
    let cond = BranchCondition::new(
        "body.nonexistent.deep",
        BranchOperator::Eq,
        Some(serde_json::json!("x")),
        "step",
    );
    let result = StepResult {
        step_name: "s".into(),
        success: true,
        response_body: Some(serde_json::json!({"other": 1})),
        error: None,
        completed_at: Utc::now(),
        attempt: None,
        started_at: None,
    };
    assert!(!cond.evaluate(&result));
}

#[test]
fn chain_step_config_with_branches() {
    let step = ChainStepConfig::new("check", "api", "get_status", serde_json::json!({}))
        .with_branch(BranchCondition::new(
            "body.severity",
            BranchOperator::Eq,
            Some(serde_json::json!("high")),
            "escalate",
        ))
        .with_branch(BranchCondition::new(
            "body.severity",
            BranchOperator::Eq,
            Some(serde_json::json!("low")),
            "log-only",
        ))
        .with_default_next("notify");

    assert!(step.has_branches());
    assert_eq!(step.branches.len(), 2);
    assert_eq!(step.default_next.as_deref(), Some("notify"));
}

#[test]
fn chain_step_config_without_branches_is_not_branching() {
    let step = ChainStepConfig::new("check", "api", "get_status", serde_json::json!({}));
    assert!(!step.has_branches());
}

#[test]
fn chain_config_validate_valid_linear() {
    let config = ChainConfig::new("linear")
        .with_step(ChainStepConfig::new("a", "p", "t", serde_json::json!({})))
        .with_step(ChainStepConfig::new("b", "p", "t", serde_json::json!({})));
    assert!(config.validate().is_empty());
}

#[test]
fn chain_config_validate_valid_branches() {
    let config = ChainConfig::new("branching")
        .with_step(
            ChainStepConfig::new("check", "api", "status", serde_json::json!({}))
                .with_branch(BranchCondition::new(
                    "body.status",
                    BranchOperator::Eq,
                    Some(serde_json::json!("critical")),
                    "escalate",
                ))
                .with_default_next("log"),
        )
        .with_step(ChainStepConfig::new(
            "escalate",
            "pagerduty",
            "alert",
            serde_json::json!({}),
        ))
        .with_step(ChainStepConfig::new(
            "log",
            "logger",
            "info",
            serde_json::json!({}),
        ));
    assert!(config.validate().is_empty());
}

#[test]
fn chain_config_validate_duplicate_names() {
    let config = ChainConfig::new("dupes")
        .with_step(ChainStepConfig::new("a", "p", "t", serde_json::json!({})))
        .with_step(ChainStepConfig::new("a", "p", "t", serde_json::json!({})));
    let errors = config.validate();
    assert!(!errors.is_empty());
    assert!(errors[0].contains("duplicate step name"));
}

#[test]
fn chain_config_validate_bad_branch_target() {
    let config = ChainConfig::new("bad-target")
        .with_step(
            ChainStepConfig::new("a", "p", "t", serde_json::json!({})).with_branch(
                BranchCondition::new(
                    "success",
                    BranchOperator::Eq,
                    Some(serde_json::json!(true)),
                    "nonexistent",
                ),
            ),
        )
        .with_step(ChainStepConfig::new("b", "p", "t", serde_json::json!({})));
    let errors = config.validate();
    assert!(!errors.is_empty());
    assert!(errors[0].contains("non-existent step"));
}

#[test]
fn chain_config_validate_cycle_detection() {
    // a -> b -> a (cycle)
    let config = ChainConfig::new("cycle")
        .with_step(
            ChainStepConfig::new("a", "p", "t", serde_json::json!({})).with_default_next("b"),
        )
        .with_step(
            ChainStepConfig::new("b", "p", "t", serde_json::json!({})).with_default_next("a"),
        );
    let errors = config.validate();
    assert!(!errors.is_empty());
    assert!(errors.iter().any(|e| e.contains("cycle detected")));
}

#[test]
fn chain_config_step_index_map() {
    let config = ChainConfig::new("test")
        .with_step(ChainStepConfig::new(
            "alpha",
            "p",
            "t",
            serde_json::json!({}),
        ))
        .with_step(ChainStepConfig::new(
            "beta",
            "p",
            "t",
            serde_json::json!({}),
        ))
        .with_step(ChainStepConfig::new(
            "gamma",
            "p",
            "t",
            serde_json::json!({}),
        ));
    let map = config.step_index_map();
    assert_eq!(map.get("alpha"), Some(&0));
    assert_eq!(map.get("beta"), Some(&1));
    assert_eq!(map.get("gamma"), Some(&2));
}

#[test]
fn branch_condition_serde_roundtrip() {
    let cond = BranchCondition::new(
        "body.status",
        BranchOperator::Eq,
        Some(serde_json::json!("critical")),
        "escalate",
    );
    let json = serde_json::to_string(&cond).unwrap();
    let back: BranchCondition = serde_json::from_str(&json).unwrap();
    assert_eq!(back.field, "body.status");
    assert_eq!(back.operator, BranchOperator::Eq);
    assert_eq!(back.target, "escalate");
}

#[test]
fn chain_config_with_branches_serde_roundtrip() {
    let config = ChainConfig::new("branching")
        .with_step(
            ChainStepConfig::new("check", "api", "status", serde_json::json!({}))
                .with_branch(BranchCondition::new(
                    "body.level",
                    BranchOperator::Eq,
                    Some(serde_json::json!("high")),
                    "escalate",
                ))
                .with_default_next("log"),
        )
        .with_step(ChainStepConfig::new(
            "escalate",
            "p",
            "t",
            serde_json::json!({}),
        ))
        .with_step(ChainStepConfig::new("log", "p", "t", serde_json::json!({})));

    let json = serde_json::to_string(&config).unwrap();
    let back: ChainConfig = serde_json::from_str(&json).unwrap();
    assert_eq!(back.steps[0].branches.len(), 1);
    assert_eq!(back.steps[0].default_next.as_deref(), Some("log"));
    assert!(back.has_branches());
}

#[test]
fn backward_compatible_deserialization_no_branches() {
    // Simulate old JSON without branches or default_next fields.
    let json = r#"{
        "name": "old-chain",
        "steps": [{
            "name": "s1",
            "provider": "p",
            "action_type": "t",
            "payload_template": {}
        }]
    }"#;
    let config: ChainConfig = serde_json::from_str(json).unwrap();
    assert_eq!(config.steps[0].branches.len(), 0);
    assert!(config.steps[0].default_next.is_none());
    assert!(!config.has_branches());
}

#[test]
fn chain_config_validate_valid_with_multiple_branch_points() {
    // Chain: check -> (branch to escalate or warn) -> notify
    //        escalate -> notify
    //        warn -> notify
    let config = ChainConfig::new("multi-branch-points")
        .with_step(
            ChainStepConfig::new("check", "api", "status", serde_json::json!({}))
                .with_branch(BranchCondition::new(
                    "body.severity",
                    BranchOperator::Eq,
                    Some(serde_json::json!("high")),
                    "escalate",
                ))
                .with_branch(BranchCondition::new(
                    "body.severity",
                    BranchOperator::Eq,
                    Some(serde_json::json!("low")),
                    "warn",
                ))
                .with_default_next("notify"),
        )
        .with_step(
            ChainStepConfig::new("escalate", "pagerduty", "alert", serde_json::json!({}))
                .with_default_next("notify"),
        )
        .with_step(
            ChainStepConfig::new("warn", "slack", "message", serde_json::json!({}))
                .with_default_next("notify"),
        )
        .with_step(ChainStepConfig::new(
            "notify",
            "email",
            "send",
            serde_json::json!({}),
        ));
    assert!(
        config.validate().is_empty(),
        "valid chain with multiple branch points should have no errors"
    );
    assert!(config.has_branches());
}

#[test]
fn chain_config_validate_default_next_to_nonexistent_step() {
    let config = ChainConfig::new("bad-default")
        .with_step(
            ChainStepConfig::new("a", "p", "t", serde_json::json!({})).with_default_next("ghost"),
        )
        .with_step(ChainStepConfig::new("b", "p", "t", serde_json::json!({})));
    let errors = config.validate();
    assert!(!errors.is_empty());
    assert!(
        errors
            .iter()
            .any(|e| e.contains("default_next") && e.contains("ghost")),
        "should report default_next targeting non-existent step, got: {errors:?}"
    );
}

#[test]
fn chain_config_validate_complex_cycle_a_b_c_a() {
    // A -> B -> C -> A (cycle through three steps)
    let config = ChainConfig::new("complex-cycle")
        .with_step(
            ChainStepConfig::new("a", "p", "t", serde_json::json!({})).with_default_next("b"),
        )
        .with_step(
            ChainStepConfig::new("b", "p", "t", serde_json::json!({})).with_default_next("c"),
        )
        .with_step(
            ChainStepConfig::new("c", "p", "t", serde_json::json!({})).with_default_next("a"),
        );
    let errors = config.validate();
    assert!(
        errors.iter().any(|e| e.contains("cycle detected")),
        "should detect A->B->C->A cycle, got: {errors:?}"
    );
}

#[test]
fn backward_compatible_chain_state_deserialization() {
    // Simulate old ChainState JSON without execution_path or sub-chain fields.
    let json = serde_json::json!({
        "chain_id": "abc",
        "chain_name": "test",
        "origin_action": {
            "id": "id1",
            "namespace": "ns",
            "tenant": "t",
            "provider": "p",
            "action_type": "at",
            "payload": {},
            "created_at": "2026-01-01T00:00:00Z"
        },
        "current_step": 0,
        "total_steps": 1,
        "status": "running",
        "step_results": [null],
        "started_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-01T00:00:00Z",
        "namespace": "ns",
        "tenant": "t"
    });
    let state: ChainState = serde_json::from_value(json).unwrap();
    assert!(state.execution_path.is_empty());
    assert!(state.parent_chain_id.is_none());
    assert!(state.parent_step_index.is_none());
    assert!(state.child_chain_ids.is_empty());
}

#[test]
fn new_sub_chain_constructor() {
    let step = ChainStepConfig::new_sub_chain("invoke-notify", "notify-chain");
    assert_eq!(step.name, "invoke-notify");
    assert_eq!(step.sub_chain.as_deref(), Some("notify-chain"));
    assert!(step.provider.is_empty());
    assert!(step.action_type.is_empty());
    assert!(step.is_sub_chain());
}

#[test]
fn regular_step_is_not_sub_chain() {
    let step = ChainStepConfig::new("do-thing", "provider-a", "action", serde_json::json!({}));
    assert!(!step.is_sub_chain());
}

#[test]
fn sub_chain_step_with_branches() {
    let step = ChainStepConfig::new_sub_chain("invoke", "child-chain")
        .with_branch(BranchCondition::new(
            "success",
            BranchOperator::Eq,
            Some(serde_json::Value::Bool(true)),
            "next-step",
        ))
        .with_on_failure(StepFailurePolicy::Skip);
    assert!(step.is_sub_chain());
    assert!(step.has_branches());
    assert_eq!(step.on_failure, Some(StepFailurePolicy::Skip));
}

#[test]
fn validate_rejects_sub_chain_with_provider() {
    let config = ChainConfig::new("bad").with_step({
        let mut step = ChainStepConfig::new("s1", "provider-a", "action", serde_json::json!({}));
        step.sub_chain = Some("other-chain".into());
        step
    });
    let errors = config.validate();
    assert!(errors.iter().any(|e| e.contains("mutually exclusive")));
}

#[test]
fn validate_chain_graph_no_cycles() {
    let mut chains = HashMap::new();
    chains.insert(
        "parent".into(),
        ChainConfig::new("parent")
            .with_step(ChainStepConfig::new_sub_chain("s1", "child"))
            .with_step(ChainStepConfig::new("s2", "p", "t", serde_json::json!({}))),
    );
    chains.insert(
        "child".into(),
        ChainConfig::new("child").with_step(ChainStepConfig::new(
            "s1",
            "p",
            "t",
            serde_json::json!({}),
        )),
    );
    assert!(validate_chain_graph(&chains).is_empty());
}

#[test]
fn validate_chain_graph_direct_cycle() {
    let mut chains = HashMap::new();
    chains.insert(
        "a".into(),
        ChainConfig::new("a").with_step(ChainStepConfig::new_sub_chain("s1", "b")),
    );
    chains.insert(
        "b".into(),
        ChainConfig::new("b").with_step(ChainStepConfig::new_sub_chain("s1", "a")),
    );
    let errors = validate_chain_graph(&chains);
    assert!(errors.iter().any(|e| e.contains("cycle")));
}

#[test]
fn validate_chain_graph_transitive_cycle() {
    let mut chains = HashMap::new();
    chains.insert(
        "a".into(),
        ChainConfig::new("a").with_step(ChainStepConfig::new_sub_chain("s1", "b")),
    );
    chains.insert(
        "b".into(),
        ChainConfig::new("b").with_step(ChainStepConfig::new_sub_chain("s1", "c")),
    );
    chains.insert(
        "c".into(),
        ChainConfig::new("c").with_step(ChainStepConfig::new_sub_chain("s1", "a")),
    );
    let errors = validate_chain_graph(&chains);
    assert!(errors.iter().any(|e| e.contains("cycle")));
}

#[test]
fn validate_chain_graph_self_reference() {
    let mut chains = HashMap::new();
    chains.insert(
        "self-ref".into(),
        ChainConfig::new("self-ref").with_step(ChainStepConfig::new_sub_chain("s1", "self-ref")),
    );
    let errors = validate_chain_graph(&chains);
    assert!(errors.iter().any(|e| e.contains("cycle")));
}

#[test]
fn validate_chain_graph_unknown_reference() {
    let mut chains = HashMap::new();
    chains.insert(
        "parent".into(),
        ChainConfig::new("parent").with_step(ChainStepConfig::new_sub_chain("s1", "nonexistent")),
    );
    let errors = validate_chain_graph(&chains);
    assert!(errors.iter().any(|e| e.contains("unknown sub-chain")));
}

#[test]
fn waiting_sub_chain_status_serde() {
    let json = serde_json::to_string(&ChainStatus::WaitingSubChain).unwrap();
    assert_eq!(json, "\"waiting_sub_chain\"");
    let back: ChainStatus = serde_json::from_str(&json).unwrap();
    assert_eq!(back, ChainStatus::WaitingSubChain);
}

#[test]
fn sub_chain_step_serde_roundtrip() {
    let step = ChainStepConfig::new_sub_chain("invoke-notify", "notify-chain").with_delay(10);
    let json = serde_json::to_string(&step).unwrap();
    let back: ChainStepConfig = serde_json::from_str(&json).unwrap();
    assert_eq!(back.sub_chain.as_deref(), Some("notify-chain"));
    assert!(back.is_sub_chain());
    assert!(back.provider.is_empty());
    assert_eq!(back.delay_seconds, Some(10));
}

#[test]
fn backward_compatible_step_deserialization_no_sub_chain() {
    let json = r#"{
        "name": "old-step",
        "provider": "p",
        "action_type": "t",
        "payload_template": {}
    }"#;
    let step: ChainStepConfig = serde_json::from_str(json).unwrap();
    assert!(step.sub_chain.is_none());
    assert!(!step.is_sub_chain());
}

#[test]
fn branch_condition_evaluate_gt_number() {
    let cond = BranchCondition::new(
        "body.count",
        BranchOperator::Gt,
        Some(serde_json::json!(5)),
        "high",
    );
    // count=10 > 5 → true
    let result_true = StepResult {
        step_name: "check".into(),
        success: true,
        response_body: Some(serde_json::json!({"count": 10})),
        error: None,
        completed_at: Utc::now(),
        attempt: None,
        started_at: None,
    };
    assert!(cond.evaluate(&result_true));

    // count=3 > 5 → false
    let result_false = StepResult {
        step_name: "check".into(),
        success: true,
        response_body: Some(serde_json::json!({"count": 3})),
        error: None,
        completed_at: Utc::now(),
        attempt: None,
        started_at: None,
    };
    assert!(!cond.evaluate(&result_false));
}

#[test]
fn branch_condition_evaluate_lt_number() {
    let cond = BranchCondition::new(
        "body.count",
        BranchOperator::Lt,
        Some(serde_json::json!(5)),
        "low",
    );
    // count=3 < 5 → true
    let result_true = StepResult {
        step_name: "check".into(),
        success: true,
        response_body: Some(serde_json::json!({"count": 3})),
        error: None,
        completed_at: Utc::now(),
        attempt: None,
        started_at: None,
    };
    assert!(cond.evaluate(&result_true));

    // count=10 < 5 → false
    let result_false = StepResult {
        step_name: "check".into(),
        success: true,
        response_body: Some(serde_json::json!({"count": 10})),
        error: None,
        completed_at: Utc::now(),
        attempt: None,
        started_at: None,
    };
    assert!(!cond.evaluate(&result_false));
}

#[test]
fn branch_condition_evaluate_gte_number() {
    let cond = BranchCondition::new(
        "body.count",
        BranchOperator::Gte,
        Some(serde_json::json!(5)),
        "at-least",
    );
    // count=10 >= 5 → true
    let result_above = StepResult {
        step_name: "check".into(),
        success: true,
        response_body: Some(serde_json::json!({"count": 10})),
        error: None,
        completed_at: Utc::now(),
        attempt: None,
        started_at: None,
    };
    assert!(cond.evaluate(&result_above));

    // count=5 >= 5 → true (boundary)
    let result_equal = StepResult {
        step_name: "check".into(),
        success: true,
        response_body: Some(serde_json::json!({"count": 5})),
        error: None,
        completed_at: Utc::now(),
        attempt: None,
        started_at: None,
    };
    assert!(cond.evaluate(&result_equal));

    // count=3 >= 5 → false
    let result_below = StepResult {
        step_name: "check".into(),
        success: true,
        response_body: Some(serde_json::json!({"count": 3})),
        error: None,
        completed_at: Utc::now(),
        attempt: None,
        started_at: None,
    };
    assert!(!cond.evaluate(&result_below));
}

#[test]
fn branch_condition_evaluate_lte_number() {
    let cond = BranchCondition::new(
        "body.count",
        BranchOperator::Lte,
        Some(serde_json::json!(5)),
        "at-most",
    );
    // count=3 <= 5 → true
    let result_below = StepResult {
        step_name: "check".into(),
        success: true,
        response_body: Some(serde_json::json!({"count": 3})),
        error: None,
        completed_at: Utc::now(),
        attempt: None,
        started_at: None,
    };
    assert!(cond.evaluate(&result_below));

    // count=5 <= 5 → true (boundary)
    let result_equal = StepResult {
        step_name: "check".into(),
        success: true,
        response_body: Some(serde_json::json!({"count": 5})),
        error: None,
        completed_at: Utc::now(),
        attempt: None,
        started_at: None,
    };
    assert!(cond.evaluate(&result_equal));

    // count=10 <= 5 → false
    let result_above = StepResult {
        step_name: "check".into(),
        success: true,
        response_body: Some(serde_json::json!({"count": 10})),
        error: None,
        completed_at: Utc::now(),
        attempt: None,
        started_at: None,
    };
    assert!(!cond.evaluate(&result_above));
}

#[test]
fn branch_condition_evaluate_gt_string() {
    let cond = BranchCondition::new(
        "body.grade",
        BranchOperator::Gt,
        Some(serde_json::json!("a")),
        "after-a",
    );
    // "b" > "a" lexicographically → true
    let result_true = StepResult {
        step_name: "check".into(),
        success: true,
        response_body: Some(serde_json::json!({"grade": "b"})),
        error: None,
        completed_at: Utc::now(),
        attempt: None,
        started_at: None,
    };
    assert!(cond.evaluate(&result_true));

    // "a" > "a" → false (not strictly greater)
    let result_equal = StepResult {
        step_name: "check".into(),
        success: true,
        response_body: Some(serde_json::json!({"grade": "a"})),
        error: None,
        completed_at: Utc::now(),
        attempt: None,
        started_at: None,
    };
    assert!(!cond.evaluate(&result_equal));
}

#[test]
fn branch_condition_evaluate_numeric_type_mismatch() {
    // Field value is a string, condition value is a number → false
    let cond = BranchCondition::new(
        "body.count",
        BranchOperator::Gt,
        Some(serde_json::json!(5)),
        "step",
    );
    let result = StepResult {
        step_name: "check".into(),
        success: true,
        response_body: Some(serde_json::json!({"count": "not-a-number"})),
        error: None,
        completed_at: Utc::now(),
        attempt: None,
        started_at: None,
    };
    assert!(!cond.evaluate(&result));
}

#[test]
fn branch_condition_evaluate_gt_missing_field() {
    let cond = BranchCondition::new(
        "body.nonexistent",
        BranchOperator::Gt,
        Some(serde_json::json!(5)),
        "step",
    );
    let result = StepResult {
        step_name: "check".into(),
        success: true,
        response_body: Some(serde_json::json!({"other": 10})),
        error: None,
        completed_at: Utc::now(),
        attempt: None,
        started_at: None,
    };
    assert!(!cond.evaluate(&result));
}

#[test]
fn branch_condition_evaluate_gt_no_value() {
    // Gt without a comparison value → false
    let cond = BranchCondition::new("body.count", BranchOperator::Gt, None, "step");
    let result = StepResult {
        step_name: "check".into(),
        success: true,
        response_body: Some(serde_json::json!({"count": 10})),
        error: None,
        completed_at: Utc::now(),
        attempt: None,
        started_at: None,
    };
    assert!(!cond.evaluate(&result));
}

#[test]
fn branch_operator_serde_roundtrip_numeric() {
    let operators = vec![
        (BranchOperator::Eq, "\"eq\""),
        (BranchOperator::Neq, "\"neq\""),
        (BranchOperator::Contains, "\"contains\""),
        (BranchOperator::Exists, "\"exists\""),
        (BranchOperator::Gt, "\"gt\""),
        (BranchOperator::Lt, "\"lt\""),
        (BranchOperator::Gte, "\"gte\""),
        (BranchOperator::Lte, "\"lte\""),
    ];
    for (op, expected_json) in &operators {
        let json = serde_json::to_string(op).unwrap();
        assert_eq!(&json, expected_json, "serialization mismatch for {op:?}");
        let back: BranchOperator = serde_json::from_str(&json).unwrap();
        assert_eq!(&back, op, "deserialization mismatch for {expected_json}");
    }
}

// -- Parallel step tests ------------------------------------------------

#[test]
fn parallel_join_policy_defaults() {
    assert_eq!(ParallelJoinPolicy::default(), ParallelJoinPolicy::All);
}

#[test]
fn parallel_failure_policy_defaults() {
    assert_eq!(
        ParallelFailurePolicy::default(),
        ParallelFailurePolicy::FailFast
    );
}

#[test]
fn parallel_step_constructor() {
    let group = ParallelStepGroup {
        steps: vec![
            ChainStepConfig::new("notify_slack", "slack", "send", serde_json::json!({})),
            ChainStepConfig::new("notify_email", "email", "send", serde_json::json!({})),
        ],
        join: ParallelJoinPolicy::All,
        on_failure: ParallelFailurePolicy::FailFast,
        timeout_seconds: Some(30),
        max_concurrency: None,
    };
    let step = ChainStepConfig::new_parallel("fan-out", group);
    assert_eq!(step.name, "fan-out");
    assert!(step.is_parallel());
    assert!(!step.is_sub_chain());
    assert!(step.provider.is_empty());
    assert_eq!(step.parallel.as_ref().unwrap().steps.len(), 2);
    assert_eq!(step.parallel.as_ref().unwrap().timeout_seconds, Some(30));
}

#[test]
fn parallel_step_is_parallel() {
    let group = ParallelStepGroup {
        steps: vec![ChainStepConfig::new("a", "p", "t", serde_json::json!({}))],
        join: ParallelJoinPolicy::Any,
        on_failure: ParallelFailurePolicy::BestEffort,
        timeout_seconds: None,
        max_concurrency: None,
    };
    let step = ChainStepConfig::new("test", "p", "t", serde_json::json!({})).with_parallel(group);
    assert!(step.is_parallel());
}

#[test]
fn step_kind_matches_each_constructor() {
    let provider = ChainStepConfig::new("a", "email", "send", serde_json::json!({}));
    assert!(matches!(provider.kind(), StepKind::Provider));

    let sub = ChainStepConfig::new_sub_chain("b", "child");
    assert!(matches!(sub.kind(), StepKind::SubChain("child")));

    let group = ParallelStepGroup {
        steps: vec![ChainStepConfig::new("x", "p", "t", serde_json::json!({}))],
        join: ParallelJoinPolicy::All,
        on_failure: ParallelFailurePolicy::FailFast,
        timeout_seconds: None,
        max_concurrency: None,
    };
    let parallel = ChainStepConfig::new_parallel("c", group);
    assert!(matches!(parallel.kind(), StepKind::Parallel(g) if g.steps.len() == 1));

    let timer = ChainStepConfig::new_timer(
        "d",
        TimerStepConfig {
            duration_seconds: Some(60),
            until: None,
        },
    );
    assert!(matches!(
        timer.kind(),
        StepKind::Timer(t) if t.duration_seconds == Some(60)
    ));

    let signal = ChainStepConfig::new_wait_for_signal(
        "e",
        SignalStepConfig {
            signal_name: "approved".into(),
            timeout_seconds: None,
            on_timeout: None,
        },
    );
    assert!(matches!(
        signal.kind(),
        StepKind::Signal(s) if s.signal_name == "approved"
    ));

    let worker = ChainStepConfig::new_worker(
        "f",
        WorkerStepConfig {
            queue: "builds".into(),
            action_type: None,
            timeout_seconds: None,
            max_attempts: None,
        },
        serde_json::json!({}),
    );
    assert!(matches!(
        worker.kind(),
        StepKind::Worker(w) if w.queue == "builds"
    ));

    let dispatch = ChainStepConfig::new_dispatch(
        "g",
        DispatchStepConfig {
            provider: "router".into(),
            action_type: "detector.verdict".into(),
            dedup_key: Some("{{chain_id}}".into()),
            inherit_metadata: true,
        },
        serde_json::json!({}),
    );
    assert!(matches!(
        dispatch.kind(),
        StepKind::Dispatch(d) if d.provider == "router"
    ));
}

#[test]
fn step_kind_precedence_on_invalid_multi_kind_step() {
    // An (invalid) step setting several kinds resolves by the documented
    // precedence — timer wins over worker, worker over sub_chain.
    let mut step = ChainStepConfig::new_sub_chain("multi", "child");
    step.worker = Some(WorkerStepConfig {
        queue: "q".into(),
        action_type: None,
        timeout_seconds: None,
        max_attempts: None,
    });
    assert!(matches!(step.kind(), StepKind::Worker(_)));
    step.timer = Some(TimerStepConfig {
        duration_seconds: Some(1),
        until: None,
    });
    assert!(matches!(step.kind(), StepKind::Timer(_)));
    // validate() still sees every field set on the invalid step.
    let config = ChainConfig::new("c").with_step(step);
    assert!(
        config
            .validate()
            .iter()
            .any(|e| e.contains("multiple step kinds"))
    );
}

#[test]
fn step_kind_labels_match_definition_field_names() {
    let group = ParallelStepGroup {
        steps: vec![],
        join: ParallelJoinPolicy::All,
        on_failure: ParallelFailurePolicy::FailFast,
        timeout_seconds: None,
        max_concurrency: None,
    };
    let timer = TimerStepConfig {
        duration_seconds: Some(1),
        until: None,
    };
    let signal = SignalStepConfig {
        signal_name: "s".into(),
        timeout_seconds: None,
        on_timeout: None,
    };
    let worker = WorkerStepConfig {
        queue: "q".into(),
        action_type: None,
        timeout_seconds: None,
        max_attempts: None,
    };
    let dispatch = DispatchStepConfig {
        provider: "p".into(),
        action_type: "a".into(),
        dedup_key: None,
        inherit_metadata: true,
    };
    assert_eq!(StepKind::Provider.label(), "provider");
    assert_eq!(StepKind::SubChain("c").label(), "sub_chain");
    assert_eq!(StepKind::Parallel(&group).label(), "parallel");
    assert_eq!(StepKind::Timer(&timer).label(), "timer");
    assert_eq!(StepKind::Signal(&signal).label(), "wait_for_signal");
    assert_eq!(StepKind::Worker(&worker).label(), "worker");
    assert_eq!(StepKind::Dispatch(&dispatch).label(), "dispatch");
}

#[test]
fn dispatch_step_validates_target_and_exclusivity() {
    let valid = ChainStepConfig::new_dispatch(
        "route",
        DispatchStepConfig {
            provider: "router".into(),
            action_type: "detector.verdict".into(),
            dedup_key: Some("{{origin.dedup_key}}:policy-v2".into()),
            inherit_metadata: true,
        },
        serde_json::json!({"verdict": "{{prev.body}}"}),
    );
    assert_eq!(
        ChainConfig::new("valid").with_step(valid).validate(),
        Vec::<String>::new()
    );

    let mut invalid = ChainStepConfig::new_dispatch(
        "route",
        DispatchStepConfig {
            provider: String::new(),
            action_type: String::new(),
            dedup_key: Some(String::new()),
            inherit_metadata: false,
        },
        serde_json::json!({}),
    );
    invalid.provider = "direct-provider".into();
    let errors = ChainConfig::new("invalid").with_step(invalid).validate();
    assert!(
        errors
            .iter()
            .any(|error| error.contains("multiple step kinds"))
    );
    assert!(
        errors
            .iter()
            .any(|error| error.contains("non-empty `provider`"))
    );
    assert!(
        errors
            .iter()
            .any(|error| error.contains("non-empty `action_type`"))
    );
    assert!(
        errors
            .iter()
            .any(|error| error.contains("empty `dedup_key`"))
    );
}

#[test]
fn parallel_step_serde_roundtrip() {
    let group = ParallelStepGroup {
        steps: vec![
            ChainStepConfig::new("a", "p1", "t1", serde_json::json!({"key": "val"})),
            ChainStepConfig::new("b", "p2", "t2", serde_json::json!({})),
        ],
        join: ParallelJoinPolicy::Any,
        on_failure: ParallelFailurePolicy::BestEffort,
        timeout_seconds: Some(60),
        max_concurrency: None,
    };
    let step = ChainStepConfig::new_parallel("parallel-step", group);
    let json = serde_json::to_string(&step).unwrap();
    let back: ChainStepConfig = serde_json::from_str(&json).unwrap();
    assert!(back.is_parallel());
    let g = back.parallel.unwrap();
    assert_eq!(g.steps.len(), 2);
    assert_eq!(g.join, ParallelJoinPolicy::Any);
    assert_eq!(g.on_failure, ParallelFailurePolicy::BestEffort);
    assert_eq!(g.timeout_seconds, Some(60));
}

#[test]
fn backward_compatible_step_deserialization_no_parallel() {
    let json = r#"{
        "name": "old-step",
        "provider": "p",
        "action_type": "t",
        "payload_template": {}
    }"#;
    let step: ChainStepConfig = serde_json::from_str(json).unwrap();
    assert!(!step.is_parallel());
    assert!(step.parallel.is_none());
}

#[test]
fn validate_rejects_empty_parallel_group() {
    let group = ParallelStepGroup {
        steps: vec![],
        join: ParallelJoinPolicy::All,
        on_failure: ParallelFailurePolicy::FailFast,
        timeout_seconds: None,
        max_concurrency: None,
    };
    let config = ChainConfig::new("bad").with_step(ChainStepConfig::new_parallel("p", group));
    let errors = config.validate();
    assert!(errors.iter().any(|e| e.contains("at least one sub-step")));
}

#[test]
fn validate_rejects_nested_parallel() {
    let inner = ParallelStepGroup {
        steps: vec![ChainStepConfig::new(
            "inner",
            "p",
            "t",
            serde_json::json!({}),
        )],
        join: ParallelJoinPolicy::All,
        on_failure: ParallelFailurePolicy::FailFast,
        timeout_seconds: None,
        max_concurrency: None,
    };
    let outer = ParallelStepGroup {
        steps: vec![ChainStepConfig::new_parallel("nested", inner)],
        join: ParallelJoinPolicy::All,
        on_failure: ParallelFailurePolicy::FailFast,
        timeout_seconds: None,
        max_concurrency: None,
    };
    let config = ChainConfig::new("bad").with_step(ChainStepConfig::new_parallel("p", outer));
    let errors = config.validate();
    assert!(errors.iter().any(|e| e.contains("nested parallel")));
}

#[test]
fn validate_rejects_sub_chain_in_parallel() {
    let group = ParallelStepGroup {
        steps: vec![ChainStepConfig::new_sub_chain("invoke", "other-chain")],
        join: ParallelJoinPolicy::All,
        on_failure: ParallelFailurePolicy::FailFast,
        timeout_seconds: None,
        max_concurrency: None,
    };
    let config = ChainConfig::new("bad").with_step(ChainStepConfig::new_parallel("p", group));
    let errors = config.validate();
    assert!(errors.iter().any(|e| e.contains("sub-chains not allowed")));
}

#[test]
fn validate_rejects_branches_on_parallel_sub_step() {
    let group = ParallelStepGroup {
        steps: vec![
            ChainStepConfig::new("a", "p", "t", serde_json::json!({})).with_default_next("b"),
        ],
        join: ParallelJoinPolicy::All,
        on_failure: ParallelFailurePolicy::FailFast,
        timeout_seconds: None,
        max_concurrency: None,
    };
    let config = ChainConfig::new("bad")
        .with_step(ChainStepConfig::new_parallel("p", group))
        .with_step(ChainStepConfig::new("b", "p", "t", serde_json::json!({})));
    let errors = config.validate();
    assert!(errors.iter().any(|e| e.contains("branches not allowed")));
}

#[test]
fn validate_rejects_duplicate_sub_step_names() {
    let group = ParallelStepGroup {
        steps: vec![
            ChainStepConfig::new("dup", "p1", "t1", serde_json::json!({})),
            ChainStepConfig::new("dup", "p2", "t2", serde_json::json!({})),
        ],
        join: ParallelJoinPolicy::All,
        on_failure: ParallelFailurePolicy::FailFast,
        timeout_seconds: None,
        max_concurrency: None,
    };
    let config = ChainConfig::new("bad").with_step(ChainStepConfig::new_parallel("p", group));
    let errors = config.validate();
    assert!(errors.iter().any(|e| e.contains("duplicate sub-step name")));
}

#[test]
fn validate_rejects_sub_step_name_conflict_with_chain_step() {
    let group = ParallelStepGroup {
        steps: vec![ChainStepConfig::new(
            "conflicting",
            "p1",
            "t1",
            serde_json::json!({}),
        )],
        join: ParallelJoinPolicy::All,
        on_failure: ParallelFailurePolicy::FailFast,
        timeout_seconds: None,
        max_concurrency: None,
    };
    let config = ChainConfig::new("bad")
        .with_step(ChainStepConfig::new_parallel("p", group))
        .with_step(ChainStepConfig::new(
            "conflicting",
            "p",
            "t",
            serde_json::json!({}),
        ));
    let errors = config.validate();
    assert!(
        errors
            .iter()
            .any(|e| e.contains("conflicts with top-level"))
    );
}

#[test]
fn validate_allows_branches_on_parent_parallel_step() {
    let group = ParallelStepGroup {
        steps: vec![
            ChainStepConfig::new("notify_slack", "slack", "send", serde_json::json!({})),
            ChainStepConfig::new("notify_email", "email", "send", serde_json::json!({})),
        ],
        join: ParallelJoinPolicy::All,
        on_failure: ParallelFailurePolicy::FailFast,
        timeout_seconds: None,
        max_concurrency: None,
    };
    let config = ChainConfig::new("good")
        .with_step(
            ChainStepConfig::new_parallel("fan-out", group)
                .with_branch(BranchCondition::new(
                    "success",
                    BranchOperator::Eq,
                    Some(serde_json::Value::Bool(true)),
                    "done",
                ))
                .with_default_next("fallback"),
        )
        .with_step(ChainStepConfig::new(
            "done",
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
    assert!(
        config.validate().is_empty(),
        "parent parallel step with branches should be valid"
    );
}

#[test]
fn parallel_execution_state_serde_roundtrip() {
    let state = ParallelExecutionState {
        step_name: "fan-out".into(),
        step_index: 1,
        sub_steps: HashMap::from([
            ("a".into(), ParallelSubStepStatus::Completed),
            ("b".into(), ParallelSubStepStatus::Running),
        ]),
        started_at: Utc::now(),
        expires_at: None,
    };
    let json = serde_json::to_string(&state).unwrap();
    let back: ParallelExecutionState = serde_json::from_str(&json).unwrap();
    assert_eq!(back.step_name, "fan-out");
    assert_eq!(back.sub_steps.len(), 2);
    assert_eq!(
        back.sub_steps.get("a"),
        Some(&ParallelSubStepStatus::Completed)
    );
}

#[test]
fn chain_state_with_parallel_fields_serde_roundtrip() {
    let json = serde_json::json!({
        "chain_id": "abc",
        "chain_name": "test",
        "origin_action": {
            "id": "id1",
            "namespace": "ns",
            "tenant": "t",
            "provider": "p",
            "action_type": "at",
            "payload": {},
            "created_at": "2026-01-01T00:00:00Z"
        },
        "current_step": 0,
        "total_steps": 1,
        "status": "waiting_parallel",
        "step_results": [null],
        "started_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-01T00:00:00Z",
        "namespace": "ns",
        "tenant": "t",
        "parallel_sub_results": {
            "notify_slack": {
                "step_name": "notify_slack",
                "success": true,
                "response_body": {"ok": true},
                "error": null,
                "completed_at": "2026-01-01T00:00:01Z"
            }
        }
    });
    let state: ChainState = serde_json::from_value(json).unwrap();
    assert_eq!(state.status, ChainStatus::WaitingParallel);
    assert_eq!(state.parallel_sub_results.len(), 1);
    assert!(
        state
            .parallel_sub_results
            .get("notify_slack")
            .unwrap()
            .success
    );
}

#[test]
fn backward_compatible_chain_state_no_parallel_fields() {
    // Old JSON without parallel_state or parallel_sub_results.
    let json = serde_json::json!({
        "chain_id": "abc",
        "chain_name": "test",
        "origin_action": {
            "id": "id1",
            "namespace": "ns",
            "tenant": "t",
            "provider": "p",
            "action_type": "at",
            "payload": {},
            "created_at": "2026-01-01T00:00:00Z"
        },
        "current_step": 0,
        "total_steps": 1,
        "status": "running",
        "step_results": [null],
        "started_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-01T00:00:00Z",
        "namespace": "ns",
        "tenant": "t"
    });
    let state: ChainState = serde_json::from_value(json).unwrap();
    assert!(state.parallel_state.is_none());
    assert!(state.parallel_sub_results.is_empty());
}

#[test]
fn waiting_parallel_status_serde() {
    let json = serde_json::to_string(&ChainStatus::WaitingParallel).unwrap();
    assert_eq!(json, "\"waiting_parallel\"");
    let back: ChainStatus = serde_json::from_str(&json).unwrap();
    assert_eq!(back, ChainStatus::WaitingParallel);
}

#[test]
fn validate_rejects_parallel_with_provider() {
    let group = ParallelStepGroup {
        steps: vec![ChainStepConfig::new("a", "p", "t", serde_json::json!({}))],
        join: ParallelJoinPolicy::All,
        on_failure: ParallelFailurePolicy::FailFast,
        timeout_seconds: None,
        max_concurrency: None,
    };
    let config = ChainConfig::new("bad").with_step({
        let mut step = ChainStepConfig::new("s1", "provider-a", "action", serde_json::json!({}));
        step.parallel = Some(Box::new(group));
        step
    });
    let errors = config.validate();
    assert!(errors.iter().any(|e| e.contains("parallel")
        && e.contains("provider")
        && e.contains("mutually exclusive")));
}

#[test]
fn validate_rejects_parallel_with_sub_chain() {
    let group = ParallelStepGroup {
        steps: vec![ChainStepConfig::new("a", "p", "t", serde_json::json!({}))],
        join: ParallelJoinPolicy::All,
        on_failure: ParallelFailurePolicy::FailFast,
        timeout_seconds: None,
        max_concurrency: None,
    };
    let config = ChainConfig::new("bad").with_step({
        let mut step = ChainStepConfig::new_sub_chain("s1", "other");
        step.parallel = Some(Box::new(group));
        step
    });
    let errors = config.validate();
    assert!(errors.iter().any(|e| e.contains("parallel")
        && e.contains("sub_chain")
        && e.contains("mutually exclusive")));
}

#[test]
fn validate_rejects_zero_max_concurrency() {
    let group = ParallelStepGroup {
        steps: vec![ChainStepConfig::new("a", "p", "t", serde_json::json!({}))],
        join: ParallelJoinPolicy::All,
        on_failure: ParallelFailurePolicy::FailFast,
        timeout_seconds: None,
        max_concurrency: Some(0),
    };
    let config = ChainConfig::new("bad").with_step(ChainStepConfig::new_parallel("p", group));
    let errors = config.validate();
    assert!(errors.iter().any(|e| e.contains("max_concurrency")));
}

#[test]
fn validate_accepts_valid_max_concurrency() {
    let group = ParallelStepGroup {
        steps: vec![
            ChainStepConfig::new("a", "p1", "t1", serde_json::json!({})),
            ChainStepConfig::new("b", "p2", "t2", serde_json::json!({})),
        ],
        join: ParallelJoinPolicy::All,
        on_failure: ParallelFailurePolicy::FailFast,
        timeout_seconds: None,
        max_concurrency: Some(2),
    };
    let config = ChainConfig::new("good").with_step(ChainStepConfig::new_parallel("p", group));
    let errors = config.validate();
    assert!(errors.is_empty(), "expected no errors: {errors:?}");
}

#[test]
fn retry_policy_compute_delay_fixed() {
    let policy = RetryPolicy {
        max_retries: 3,
        backoff_ms: 1000,
        strategy: RetryBackoffStrategy::Fixed,
        jitter_ms: None,
    };
    assert_eq!(policy.compute_delay_ms(1), 1000);
    assert_eq!(policy.compute_delay_ms(2), 1000);
    assert_eq!(policy.compute_delay_ms(3), 1000);
}

#[test]
fn retry_policy_compute_delay_linear() {
    let policy = RetryPolicy {
        max_retries: 3,
        backoff_ms: 500,
        strategy: RetryBackoffStrategy::Linear,
        jitter_ms: None,
    };
    assert_eq!(policy.compute_delay_ms(1), 500);
    assert_eq!(policy.compute_delay_ms(2), 1000);
    assert_eq!(policy.compute_delay_ms(3), 1500);
}

#[test]
fn retry_policy_compute_delay_exponential() {
    let policy = RetryPolicy {
        max_retries: 3,
        backoff_ms: 100,
        strategy: RetryBackoffStrategy::Exponential,
        jitter_ms: None,
    };
    assert_eq!(policy.compute_delay_ms(1), 100);
    assert_eq!(policy.compute_delay_ms(2), 200);
    assert_eq!(policy.compute_delay_ms(3), 400);
}

#[test]
fn retry_policy_compute_delay_with_jitter() {
    let policy = RetryPolicy {
        max_retries: 3,
        backoff_ms: 1000,
        strategy: RetryBackoffStrategy::Fixed,
        jitter_ms: Some(200),
    };
    // Deterministic jitter: base + jitter/2 = 1000 + 100 = 1100
    assert_eq!(policy.compute_delay_ms(1), 1100);
}

#[test]
fn retry_policy_serde_roundtrip() {
    let policy = RetryPolicy {
        max_retries: 5,
        backoff_ms: 2000,
        strategy: RetryBackoffStrategy::Exponential,
        jitter_ms: Some(500),
    };
    let json = serde_json::to_string(&policy).unwrap();
    let parsed: RetryPolicy = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.max_retries, 5);
    assert_eq!(parsed.backoff_ms, 2000);
    assert_eq!(parsed.strategy, RetryBackoffStrategy::Exponential);
    assert_eq!(parsed.jitter_ms, Some(500));
}

#[test]
fn validate_rejects_retry_on_sub_chain() {
    let mut config =
        ChainConfig::new("test").with_step(ChainStepConfig::new_sub_chain("step1", "other-chain"));
    config.steps[0].retry = Some(RetryPolicy {
        max_retries: 3,
        backoff_ms: 1000,
        strategy: RetryBackoffStrategy::Fixed,
        jitter_ms: None,
    });
    let errors = config.validate();
    assert!(
        errors
            .iter()
            .any(|e| e.contains("retry") && e.contains("sub-chain"))
    );
}

#[test]
fn validate_rejects_retry_on_parallel() {
    let group = ParallelStepGroup {
        steps: vec![ChainStepConfig::new(
            "sub1",
            "p",
            "a",
            serde_json::json!({}),
        )],
        join: ParallelJoinPolicy::All,
        on_failure: ParallelFailurePolicy::FailFast,
        timeout_seconds: None,
        max_concurrency: None,
    };
    let mut config =
        ChainConfig::new("test").with_step(ChainStepConfig::new_parallel("step1", group));
    config.steps[0].retry = Some(RetryPolicy {
        max_retries: 2,
        backoff_ms: 500,
        strategy: RetryBackoffStrategy::Linear,
        jitter_ms: None,
    });
    let errors = config.validate();
    assert!(
        errors
            .iter()
            .any(|e| e.contains("retry") && e.contains("parallel"))
    );
}

#[test]
fn validate_allows_retry_on_provider_step() {
    let config = ChainConfig::new("test")
        .with_step(
            ChainStepConfig::new("step1", "webhook", "notify", serde_json::json!({})).with_retry(
                RetryPolicy {
                    max_retries: 3,
                    backoff_ms: 1000,
                    strategy: RetryBackoffStrategy::Exponential,
                    jitter_ms: Some(200),
                },
            ),
        )
        .with_step(ChainStepConfig::new(
            "step2",
            "webhook",
            "confirm",
            serde_json::json!({}),
        ));
    assert!(config.validate().is_empty());
}

#[test]
fn step_result_backward_compat_deserialize() {
    // Old StepResult without attempt/started_at fields.
    let json = r#"{"step_name":"s1","success":true,"response_body":null,"error":null,"completed_at":"2026-01-01T00:00:00Z"}"#;
    let result: StepResult = serde_json::from_str(json).unwrap();
    assert!(result.attempt.is_none());
    assert!(result.started_at.is_none());
}

#[test]
fn chain_state_backward_compat_deserialize() {
    // Verify that old ChainState JSON without step_attempts/step_history deserializes.
    let json = serde_json::json!({
        "chain_id": "c1",
        "chain_name": "test",
        "origin_action": {
            "id": "a1",
            "namespace": "ns",
            "tenant": "t",
            "provider": "p",
            "action_type": "at",
            "payload": {},
            "created_at": "2026-01-01T00:00:00Z"
        },
        "current_step": 0,
        "total_steps": 1,
        "status": "running",
        "step_results": [null],
        "started_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-01T00:00:00Z",
        "namespace": "ns",
        "tenant": "t"
    });
    let state: ChainState = serde_json::from_value(json).unwrap();
    assert!(state.step_attempts.is_empty());
    assert!(state.step_history.is_empty());
}
