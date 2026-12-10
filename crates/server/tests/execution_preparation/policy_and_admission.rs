use super::*;

#[test]
fn preparation_requires_the_actual_qualified_registration() {
    let (registry, actual) = registry();
    let config = configuration();
    let prepared = registry
        .prepare(&config, ("auth-control", "deployment"), &[8; 32])
        .unwrap();
    let action = Action::new(
        "prod",
        "acme",
        "requested-before-fallback",
        "execute",
        json!({}),
    );
    assert!(prepared[0].catalog().resolve(&action, &actual).is_ok());
    let definitions = std::collections::BTreeMap::from([(
        "diagnose".into(),
        acteon_core::ChainConfig::new("diagnose").with_step(acteon_core::ChainStepConfig::new(
            "investigate",
            "incident",
            "execute",
            json!({"incident":42}),
        )),
    )]);
    let plan = prepared[0]
        .qualify_chain_plan("diagnose", &definitions)
        .unwrap();
    assert!(
        plan.required_effects()
            .iter()
            .any(|e| e.operation == "chain.start")
    );
    let mut invalid = definitions;
    invalid.get_mut("diagnose").unwrap().steps[0].provider = "undeclared".into();
    assert!(
        prepared[0]
            .qualify_chain_plan("diagnose", &invalid)
            .is_err()
    );

    assert!(
        prepared[0]
            .catalog()
            .resolve(&action, &webhook().provider())
            .is_err()
    );
    let mut mismatched = ExecutionProviderRegistry::default();
    assert!(
        mismatched
            .register(actual.clone(), Some(webhook()))
            .is_err()
    );
    mismatched.register(actual, None).unwrap();
    assert!(
        mismatched
            .prepare(&config, ("auth-control", "deployment"), &[8; 32])
            .is_err()
    );
    let mut missing = config.clone();
    missing.scopes[0].routes[0].provider = "missing".into();
    assert!(
        registry
            .prepare(&missing, ("auth-control", "deployment"), &[8; 32])
            .is_err()
    );
    let mut duplicate = ExecutionProviderRegistry::default();
    let one: Arc<dyn DynProvider> = Arc::new(LogProvider::new("incident"));
    duplicate.register(one.clone(), None).unwrap();
    assert!(duplicate.register(one, None).is_err());
}

#[test]
fn deployment_policy_is_canonical_and_binds_root_admission_limits() {
    let (registry, _) = registry();
    let mut config = configuration();
    config.scopes[0]
        .subjects
        .push(PrincipalIdentity::new("agent/rowan", PrincipalKind::Agent).unwrap());
    let original = registry
        .prepare(&config, ("auth-control", "deployment"), &[8; 32])
        .unwrap();
    let mut reordered = config.clone();
    reordered.scopes[0].subjects.reverse();
    reordered.scopes[0].bootstrap = true;
    let equivalent = registry
        .prepare(&reordered, ("auth-control", "deployment"), &[8; 32])
        .unwrap();
    assert_eq!(
        original[0].policy_fingerprint(),
        equivalent[0].policy_fingerprint()
    );
    for variation in 0..3 {
        let mut changed = config.clone();
        match variation {
            0 => changed.scopes[0].root_max_units = 4,
            1 => changed.scopes[0].root_max_concurrent = 2,
            _ => changed.scopes[0].root_lifetime_ms = 30000,
        }
        let changed = registry
            .prepare(&changed, ("auth-control", "deployment"), &[8; 32])
            .unwrap();
        assert_ne!(
            original[0].policy_fingerprint(),
            changed[0].policy_fingerprint()
        );
        assert_eq!(
            original[0].catalog().fingerprint(),
            changed[0].catalog().fingerprint()
        );
    }
}

#[tokio::test]
async fn root_policy_changes_require_a_new_security_revision() {
    let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    root_policy_contract(state.clone(), state).await;
}

#[cfg(feature = "redis")]
#[tokio::test]
#[ignore = "requires ACTEON_GOVERNANCE_REDIS_URL; independent Redis clients"]
async fn independent_redis_root_admission_passes_the_contract() {
    use acteon_state_redis::{RedisConfig, RedisStateStore};
    let config = RedisConfig {
        url: std::env::var("ACTEON_GOVERNANCE_REDIS_URL").unwrap(),
        prefix: format!("root_admission_{}", uuid::Uuid::new_v4().simple()),
        ..Default::default()
    };
    scope_upgrade_cli_contract(
        Arc::new(RedisStateStore::new(&config).unwrap()),
        &format!(
            "backend = 'redis'\nurl = {:?}\nprefix = {:?}",
            config.url, config.prefix
        ),
    )
    .await;
    root_policy_contract(
        Arc::new(RedisStateStore::new(&config).unwrap()),
        Arc::new(RedisStateStore::new(&config).unwrap()),
    )
    .await;
}

#[cfg(feature = "postgres")]
#[tokio::test]
#[ignore = "requires DATABASE_URL; independent PostgreSQL clients"]
async fn independent_postgres_root_admission_passes_the_contract() {
    use acteon_state_postgres::{PostgresConfig, PostgresStateStore};
    let config = PostgresConfig {
        url: std::env::var("DATABASE_URL").unwrap(),
        table_prefix: format!("root_admission_{}_", uuid::Uuid::new_v4().simple()),
        ..Default::default()
    };
    scope_upgrade_cli_contract(
        Arc::new(PostgresStateStore::new(config.clone()).await.unwrap()),
        &format!(
            "backend = 'postgres'\nurl = {:?}\nprefix = {:?}",
            config.url, config.table_prefix
        ),
    )
    .await;
    root_policy_contract(
        Arc::new(PostgresStateStore::new(config.clone()).await.unwrap()),
        Arc::new(PostgresStateStore::new(config.clone()).await.unwrap()),
    )
    .await;
    let pool = sqlx::PgPool::connect(&config.url).await.unwrap();
    // Only tables allocated by this UUID-scoped fixture.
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
}

#[cfg(feature = "dynamodb")]
#[tokio::test]
#[ignore = "requires DYNAMODB_ENDPOINT; independent DynamoDB Local clients"]
async fn independent_dynamodb_root_admission_passes_the_contract() {
    use acteon_state_dynamodb::{DynamoConfig, DynamoStateStore, build_client, create_table};
    let config = DynamoConfig {
        endpoint_url: Some(std::env::var("DYNAMODB_ENDPOINT").unwrap()),
        table_name: format!("root_admission_{}", uuid::Uuid::new_v4().simple()),
        key_prefix: format!("root_admission_{}", uuid::Uuid::new_v4().simple()),
        ..Default::default()
    };
    let client = build_client(&config).await;
    create_table(&client, &config.table_name).await.unwrap();
    scope_upgrade_cli_contract(
        Arc::new(DynamoStateStore::new(&config).await.unwrap()),
        &format!(
            "backend = 'dynamodb'\nurl = {:?}\nprefix = {:?}\ntable_name = {:?}\nregion = {:?}",
            config.endpoint_url.as_ref().unwrap(),
            config.key_prefix,
            config.table_name,
            config.region
        ),
    )
    .await;
    root_policy_contract(
        Arc::new(DynamoStateStore::new(&config).await.unwrap()),
        Arc::new(DynamoStateStore::new(&config).await.unwrap()),
    )
    .await;
    client
        .delete_table()
        .table_name(&config.table_name)
        .send()
        .await
        .unwrap();
}

#[tokio::test]
async fn preparation_cannot_adopt_another_deployments_authentication_control_scope() {
    let (registry, _) = registry();
    let prepared = registry
        .prepare(&configuration(), ("auth-control", "deployment"), &[8; 32])
        .unwrap();
    let scope = AuthorityCoordinator::initialize(
        Arc::new(MemoryStateStore::new()),
        "prod",
        "acme",
        CoordinatorLimits::default(),
    )
    .await
    .unwrap();
    scope
        .reserve_scope(acteon_governance::ScopePurpose::AuthenticationControl {
            source_id: "another-deployment".into(),
        })
        .await
        .unwrap();
    let before = serde_json::to_value(scope.snapshot().await.unwrap()).unwrap();
    assert!(prepared[0].projector(scope.clone()).await.is_err());
    assert_eq!(
        serde_json::to_value(scope.snapshot().await.unwrap()).unwrap(),
        before
    );
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // Shared real transport covers six paths and authority inheritance.
async fn private_admission_governs_real_gateway_calls_after_modification_and_routing() {
    use std::future::IntoFuture;
    let received = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let capture = received.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/incident", listener.local_addr().unwrap());
    let router = Router::new().route(
        "/incident",
        axum::routing::post(move |axum::Json(payload): axum::Json<serde_json::Value>| {
            let capture = capture.clone();
            async move {
                capture.lock().unwrap().push(payload);
                axum::Json(json!({"accepted": true}))
            }
        }),
    );
    let server = tokio::spawn(axum::serve(listener, router).into_future());
    for (rule, fallback) in [
        (None, false),
        (
            Some(RuleAction::Modify {
                changes: json!({"value": 2}),
            }),
            false,
        ),
        (
            Some(RuleAction::Deduplicate {
                ttl_seconds: Some(300),
            }),
            false,
        ),
        (
            Some(RuleAction::Throttle {
                max_count: 1,
                window_seconds: 60,
            }),
            false,
        ),
        (
            Some(RuleAction::Reroute {
                target_provider: "incident".into(),
            }),
            false,
        ),
        (None, true),
    ] {
        let direct = rule.is_none() && !fallback;
        let modified = matches!(&rule, Some(RuleAction::Modify { .. }));
        let rerouted = matches!(&rule, Some(RuleAction::Reroute { .. })) || fallback;
        let f = dispatch_fixture(&url, rule, fallback).await;
        let before = received.lock().unwrap().len();
        let mut action = Action::new(
            "prod",
            "acme",
            if rerouted { "log" } else { "incident" },
            "execute",
            json!({"value": 1}),
        );
        action
            .metadata
            .labels
            .insert("principal".into(), "agent/imposter".into());
        action
            .metadata
            .labels
            .insert("credential_id".into(), "credential/maya".into());
        let unauthenticated = f.gateway.dispatch(action.clone(), None).await.unwrap();
        let acteon_core::ActionOutcome::Failed(error) = unauthenticated else {
            panic!("wire labels bypassed private admission");
        };
        assert_eq!(error.code, "EXECUTION_AUTHORITY_REQUIRED");
        assert_eq!(received.lock().unwrap().len(), before);
        assert!(f.coordinator.snapshot().await.unwrap().roots.is_empty());
        let missing_permits = f.prepared.provider_admission(
            acteon_server::execution_authority::ProviderAdmissionRequest {
                admission_key: "original-operation",
                handle: acteon_governance::context::ExecutionContextHandle::new(),
                execution_id: uuid::Uuid::new_v4(),
                authentication: &f.binding,
                permits: &[],
            },
            &f.coordinator,
            &f.contexts,
            f.clock.as_ref(),
        );
        let acteon_core::ActionOutcome::Failed(error) = f
            .gateway
            .dispatch_with_execution_admission(action.clone(), None, &missing_permits)
            .await
            .unwrap()
        else {
            panic!("missing permits consumed dispatch state or executed");
        };
        assert_eq!(error.code, "EXECUTION_ADMISSION_REFUSED");
        assert_eq!(received.lock().unwrap().len(), before);
        assert!(f.coordinator.snapshot().await.unwrap().roots.is_empty());
        let admission = f.prepared.provider_admission(
            acteon_server::execution_authority::ProviderAdmissionRequest {
                admission_key: "original-operation",
                handle: acteon_governance::context::ExecutionContextHandle::new(),
                execution_id: uuid::Uuid::new_v4(),
                authentication: &f.binding,
                permits: &f.permits,
            },
            &f.coordinator,
            &f.contexts,
            f.clock.as_ref(),
        );
        let outcome = f
            .gateway
            .dispatch_with_execution_admission(action.clone(), None, &admission)
            .await
            .unwrap();
        assert!(
            matches!(
                outcome,
                acteon_core::ActionOutcome::Executed(_)
                    | acteon_core::ActionOutcome::Rerouted { .. }
            ),
            "{outcome:?}"
        );
        assert_eq!(received.lock().unwrap().len(), before + 1);
        assert_eq!(
            received.lock().unwrap().last().unwrap()["payload"]["value"],
            if modified { 2 } else { 1 }
        );
        let replay = f
            .gateway
            .dispatch_with_execution_admission(action.clone(), None, &admission)
            .await
            .unwrap();
        assert!(matches!(
            replay,
            acteon_core::ActionOutcome::Executed(_)
                | acteon_core::ActionOutcome::Rerouted { .. }
                | acteon_core::ActionOutcome::Deduplicated
                | acteon_core::ActionOutcome::Throttled { .. }
        ));
        assert_eq!(received.lock().unwrap().len(), before + 1);
        let snapshot = f.coordinator.snapshot().await.unwrap();
        assert_eq!(snapshot.roots.len(), 1);
        assert_eq!(snapshot.starts.len(), 1);
        assert_eq!(snapshot.roots.values().next().unwrap().spent_units, 1);
        assert_eq!(snapshot.roots.values().next().unwrap().active_attempts, 0);
        if direct {
            let mut changed = action.clone();
            changed.payload = json!({"value": 99});
            let acteon_core::ActionOutcome::Failed(error) = f
                .gateway
                .dispatch_with_execution_admission(changed, None, &admission)
                .await
                .unwrap()
            else {
                panic!("operation key admitted changed work");
            };
            assert_eq!(error.code, "EXECUTION_ADMISSION_REFUSED");
            f.coordinator
                .change(
                    "stop-maya",
                    acteon_governance::AuthorityChange::RevokeCredential {
                        credential_id: "credential/maya".into(),
                        expected_revision: 1,
                    },
                    "operator",
                    "stop work",
                )
                .await
                .unwrap();
            let acteon_core::ActionOutcome::Failed(error) = f
                .gateway
                .dispatch_with_execution_admission(action, None, &admission)
                .await
                .unwrap()
            else {
                panic!("revoked authentication resumed work");
            };
            assert_eq!(error.code, "EXECUTION_ADMISSION_REFUSED");
            assert_eq!(received.lock().unwrap().len(), before + 1);
            assert_eq!(f.coordinator.snapshot().await.unwrap().roots.len(), 1);
        }
    }
    let f = dispatch_fixture(
        &url,
        Some(RuleAction::RequestApproval {
            notify_provider: "incident".into(),
            timeout_seconds: 3600,
            message: None,
        }),
        false,
    )
    .await;
    let before = received.lock().unwrap().len();
    let admission = f.prepared.provider_admission(
        acteon_server::execution_authority::ProviderAdmissionRequest {
            admission_key: "approval-operation",
            handle: acteon_governance::context::ExecutionContextHandle::new(),
            execution_id: uuid::Uuid::new_v4(),
            authentication: &f.binding,
            permits: &f.permits,
        },
        &f.coordinator,
        &f.contexts,
        f.clock.as_ref(),
    );
    let acteon_core::ActionOutcome::PendingApproval {
        approval_id,
        notification_sent,
        ..
    } = f
        .gateway
        .dispatch_with_execution_admission(
            Action::new("prod", "acme", "incident", "execute", json!({})),
            None,
            &admission,
        )
        .await
        .unwrap()
    else {
        panic!("expected approval");
    };
    assert!(!notification_sent);
    assert!(
        !f.gateway
            .retry_approval_notification("prod", "acme", &approval_id)
            .await
            .unwrap()
    );
    assert_eq!(received.lock().unwrap().len(), before);
    assert!(f.coordinator.snapshot().await.unwrap().roots.is_empty());
    server.abort();
}
