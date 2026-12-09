use super::*;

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
