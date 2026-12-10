use super::*;

#[test]
fn manager_intervention_footprints_must_fit_before_authority_publication() {
    let (registry, _) = registry();
    let mut config = configuration();
    let scope = &mut config.scopes[0];
    scope.routes = (0..128)
        .map(|i| acteon_server::config::ExecutionRouteConfig {
            provider: "incident".into(),
            action_type: format!("execute-{i}"),
        })
        .collect();
    scope
        .managers
        .push(acteon_server::config::ExecutionManagerConfig {
            agents: vec![],
            principal: scope.subjects[0].clone(),
            subjects: scope.subjects.clone(),
            routes: scope.routes.clone(),
            valid_from_ms: scope.valid_from_ms,
            limits: scope.credential_limits.clone(),
            can_issue_permits: true,
            can_read_history: false,
            can_reconcile: false,
            federation_trust_ids: vec![],
            can_manage_federation: false,
            reconciliation_resources: vec![],
            can_intervene: false,
            workforce: None,
        });
    registry
        .prepare(&config, ("auth-control", "deployment"), &[8; 32])
        .unwrap();
    config.scopes[0].managers[0].can_intervene = true;
    assert_eq!(
        registry
            .prepare(&config, ("auth-control", "deployment"), &[8; 32])
            .err()
            .as_deref(),
        Some("execution manager exceeds control footprint capacity"),
    );
    config.scopes[0].managers[0].routes.truncate(1);
    registry
        .prepare(&config, ("auth-control", "deployment"), &[8; 32])
        .unwrap();
}

#[tokio::test]
async fn authenticated_provider_jobs_pin_representation_and_refuse_revoked_mandates() {
    let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    authenticated_workforce_contract(state.clone(), state).await;
}

#[cfg(feature = "postgres")]
#[tokio::test]
#[ignore = "requires DATABASE_URL; independent PostgreSQL clients"]
async fn independent_postgres_authenticated_workforce_passes_the_contract() {
    use acteon_state_postgres::{PostgresConfig, PostgresStateStore};
    let config = PostgresConfig {
        url: std::env::var("DATABASE_URL").unwrap(),
        table_prefix: format!("workforce_admission_{}_", uuid::Uuid::new_v4().simple()),
        ..Default::default()
    };
    authenticated_workforce_contract(
        Arc::new(PostgresStateStore::new(config.clone()).await.unwrap()),
        Arc::new(PostgresStateStore::new(config.clone()).await.unwrap()),
    )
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
}

#[test]
fn chain_declarations_are_explicit_bounded_and_canonical() {
    let (registry, _) = registry();
    let mut config = configuration();
    let actor = config.scopes[0].subjects[0].clone();
    config.scopes[0].chains = vec![
        acteon_server::config::ExecutionChainDeclaration {
            name: "diagnose".into(),
            subjects: vec![actor.clone()],
        },
        acteon_server::config::ExecutionChainDeclaration {
            name: "investigate".into(),
            subjects: vec![actor],
        },
    ];
    let prepared = registry
        .prepare(&config, ("auth-control", "deployment"), &[8; 32])
        .unwrap();
    let mut reordered = config.clone();
    reordered.scopes[0].chains.reverse();
    assert_eq!(
        prepared[0].policy_fingerprint(),
        registry
            .prepare(&reordered, ("auth-control", "deployment"), &[8; 32])
            .unwrap()[0]
            .policy_fingerprint()
    );
    for kind in 0..4 {
        let mut invalid = config.clone();
        match kind {
            0 => invalid.scopes[0].chains[0].name = "*".into(),
            1 => invalid.scopes[0].chains[0].subjects.clear(),
            2 => {
                invalid.scopes[0].chains[0].subjects =
                    vec![PrincipalIdentity::new("outsider", PrincipalKind::Agent).unwrap()]
            }
            _ => {
                let duplicate = invalid.scopes[0].chains[0].clone();
                invalid.scopes[0].chains.push(duplicate);
            }
        }
        assert!(
            registry
                .prepare(&invalid, ("auth-control", "deployment"), &[8; 32])
                .is_err()
        );
    }
    let mut changed = config.clone();
    changed.scopes[0].chains.pop();
    assert_ne!(
        prepared[0].policy_fingerprint(),
        registry
            .prepare(&changed, ("auth-control", "deployment"), &[8; 32])
            .unwrap()[0]
            .policy_fingerprint()
    );
}

#[tokio::test]
async fn authenticated_chain_root_requires_explicit_chain_and_provider_permits() {
    let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    authenticated_chain_root_contract(state.clone(), state).await;
}

#[cfg(feature = "redis")]
#[tokio::test]
#[ignore = "requires ACTEON_GOVERNANCE_REDIS_URL; independent Redis clients"]
async fn independent_redis_authenticated_chain_root_contract() {
    use acteon_state_redis::{RedisConfig, RedisStateStore};
    let config = RedisConfig {
        url: std::env::var("ACTEON_GOVERNANCE_REDIS_URL").unwrap(),
        prefix: format!("authenticated-plan-{}", uuid::Uuid::new_v4()),
        ..Default::default()
    };
    authenticated_chain_root_contract(
        Arc::new(RedisStateStore::new(&config).unwrap()),
        Arc::new(RedisStateStore::new(&config).unwrap()),
    )
    .await;
}

#[cfg(feature = "postgres")]
#[tokio::test]
#[ignore = "requires DATABASE_URL; independent PostgreSQL clients"]
async fn independent_postgres_authenticated_chain_root_contract() {
    use acteon_state_postgres::{PostgresConfig, PostgresStateStore};
    let config = PostgresConfig {
        url: std::env::var("DATABASE_URL").unwrap(),
        table_prefix: format!("authenticated_plan_{}_", uuid::Uuid::new_v4().simple()),
        ..Default::default()
    };
    authenticated_chain_root_contract(
        Arc::new(PostgresStateStore::new(config.clone()).await.unwrap()),
        Arc::new(PostgresStateStore::new(config.clone()).await.unwrap()),
    )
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
}

#[test]
fn agent_mesh_qualification_seals_onward_intent_and_target_grant() {
    let (registry, _) = registry();
    let configured = agent_mesh_configuration();
    let prepared = registry
        .prepare(&configured, ("auth-control", "deployment"), &[8; 32])
        .unwrap();
    let mesh_digest = prepared[0]
        .agent_service_binding_digest("notifier")
        .unwrap()
        .to_owned();

    let mut without_onward = configured.clone();
    without_onward.scopes[0].agent_services[0]
        .onward_agents
        .clear();
    let prepared = registry
        .prepare(&without_onward, ("auth-control", "deployment"), &[8; 32])
        .unwrap();
    assert_ne!(
        mesh_digest,
        prepared[0]
            .agent_service_binding_digest("notifier")
            .unwrap()
    );

    let mut missing_grant = configured;
    missing_grant.scopes[0].agent_services[1].grants[0].source =
        missing_grant.scopes[0].subjects[0].clone();
    assert!(
        registry
            .prepare(&missing_grant, ("auth-control", "deployment"), &[8; 32])
            .is_err()
    );
}

#[tokio::test]
async fn agent_service_publication_requires_private_auth_before_any_permits_or_grants() {
    use acteon_server::execution_authority::{
        ExecutionAuthorityRuntime, ExecutionRuntimeDependencies,
    };
    let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let (registry, _) = registry();
    let config = agent_service_configuration();
    let prepared = registry
        .prepare(&config, ("auth-control", "deployment"), &[8; 32])
        .unwrap();
    let runtime = ExecutionAuthorityRuntime::install(
        &registry,
        prepared,
        ExecutionRuntimeDependencies {
            state: state.clone(),
            executor: acteon_executor::ExecutorConfig::default(),
            clock: Arc::new(acteon_time::SystemClock::default()),
            stream_tx: None,
            audit: None,
            encryptor: None,
            outbound_tls: None,
            signing_key: vec![8; 32].into(),
        },
    )
    .await
    .unwrap();
    let scope = AuthorityCoordinator::connect(state, "prod", "acme")
        .await
        .unwrap();
    let before = serde_json::to_value(scope.snapshot().await.unwrap()).unwrap();
    assert!(runtime.publish_deployment_permits(None).await.is_err());
    let snapshot = scope.snapshot().await.unwrap();
    assert!(snapshot.permits.is_empty());
    assert!(snapshot.agent_registry.is_empty());
    assert_eq!(
        serde_json::to_value(&snapshot.changes).unwrap(),
        before["changes"]
    );
    assert!(snapshot.roots.is_empty());
}

#[test]
fn agent_service_preparation_rejects_binding_and_independent_bound_substitution() {
    let (registry, _) = registry();
    let configuration = agent_service_configuration();
    let original = registry
        .prepare(&configuration, ("auth-control", "deployment"), &[8; 32])
        .unwrap();
    for variant in 0..9 {
        let mut config = configuration.clone();
        let scope = &mut config.scopes[0];
        match variant {
            0 => scope.agent_services[0].principal = scope.subjects[0].clone(),
            1 => scope.agent_services[0].route.provider = "undeclared".into(),
            2 => scope.agent_services[0].recipient_key_env = "INVALID=VALUE".into(),
            3 => scope.agent_services[0].grants[0].limits.max_units += 1,
            4 => scope.agent_services[0].grants[0].revision = 0,
            5 => scope.agent_services[0].endpoint = "https://unapproved.example".into(),
            6 => scope.agent_services[0].card.tenant = "another".into(),
            7 => scope.agent_services[0].registry_revision = 0,
            _ => scope.permits[0].subject = scope.subjects[1].clone(),
        }
        assert!(
            registry
                .prepare(&config, ("auth-control", "deployment"), &[8; 32])
                .is_err(),
            "variant {variant}"
        );
    }
    let mut config = configuration;
    config.scopes[0].agent_services[0].card.version = "2".into();
    let changed = registry
        .prepare(&config, ("auth-control", "deployment"), &[8; 32])
        .unwrap();
    assert_ne!(
        original[0].policy_fingerprint(),
        changed[0].policy_fingerprint()
    );
}

#[test]
fn retained_agent_service_requires_an_exact_prior_qualified_binding() {
    let (registry, _) = registry();
    let mut original = agent_service_configuration();
    let prepared = registry
        .prepare(&original, ("auth-control", "deployment"), &[8; 32])
        .unwrap();
    let digest = prepared[0]
        .agent_service_binding_digest("notifier")
        .unwrap()
        .to_owned();
    let current = original.scopes[0].agent_services[0].clone();
    original.scopes[0].agent_services[0].registry_revision = 2;
    original.scopes[0].agent_services[0].card.version = "2".into();
    original.scopes[0].retained_agent_services = serde_json::from_value(json!([{
        "card": current.card,
        "registry_revision": current.registry_revision,
        "principal": current.principal,
        "skill": current.skill,
        "endpoint": current.endpoint,
        "endpoint_id": current.endpoint_id,
        "route": current.route,
        "binding_digest": digest,
    }]))
    .unwrap();
    let replacement = registry
        .prepare(&original, ("auth-control", "deployment"), &[8; 32])
        .unwrap();
    assert_ne!(
        replacement[0]
            .agent_service_binding_digest("notifier")
            .unwrap(),
        digest
    );

    let mut wrong_digest = original.clone();
    wrong_digest.scopes[0].retained_agent_services[0].binding_digest = "f".repeat(64);
    assert!(
        registry
            .prepare(&wrong_digest, ("auth-control", "deployment"), &[8; 32])
            .is_err()
    );
    let mut non_historical = original;
    non_historical.scopes[0].retained_agent_services[0].registry_revision = 2;
    assert!(
        registry
            .prepare(&non_historical, ("auth-control", "deployment"), &[8; 32])
            .is_err()
    );
}

#[test]
fn authorization_profile_is_installed_and_part_of_service_binding() {
    let (registry, _) = registry();
    let mut configuration = agent_service_configuration();
    configuration.authorization_verifiers = serde_json::from_value(json!([{
        "id":"city-workload","revision":3,
        "endpoint":"https://identity.example/v1/verify",
        "credential_env":"ACTEON_TEST_AUTH_VERIFIER","timeout_ms":5000
    }]))
    .unwrap();
    configuration.scopes[0].agent_services[0].authorization = Some(
        serde_json::from_value(json!({
            "verifier_id":"city-workload","verifier_revision":3,
            "credential_authority":"city-identity","audience":"incident-api",
            "required_scopes":["incident.resolve"],"challenge_ttl_ms":300000
        }))
        .unwrap(),
    );
    let prepared = registry
        .prepare(&configuration, ("auth-control", "deployment"), &[8; 32])
        .unwrap();
    let first = prepared[0]
        .agent_service_binding_digest("notifier")
        .unwrap()
        .to_owned();

    let mut changed = configuration.clone();
    changed.scopes[0].agent_services[0]
        .authorization
        .as_mut()
        .unwrap()
        .audience = "operations-api".into();
    let prepared = registry
        .prepare(&changed, ("auth-control", "deployment"), &[8; 32])
        .unwrap();
    assert_ne!(
        first,
        prepared[0]
            .agent_service_binding_digest("notifier")
            .unwrap()
    );

    let mut retained_missing = configuration.clone();
    let historical = retained_missing.scopes[0].agent_services[0].clone();
    retained_missing.scopes[0].agent_services[0].registry_revision = 2;
    retained_missing.scopes[0].agent_services[0].card.version = "2".into();
    retained_missing.scopes[0].agent_services[0].authorization = None;
    retained_missing.scopes[0].retained_agent_services = serde_json::from_value(json!([{
        "card": historical.card,
        "registry_revision": historical.registry_revision,
        "principal": historical.principal,
        "skill": historical.skill,
        "endpoint": historical.endpoint,
        "endpoint_id": historical.endpoint_id,
        "route": historical.route,
        "authorization": historical.authorization,
        "binding_digest": first,
    }]))
    .unwrap();
    retained_missing.authorization_verifiers.clear();
    assert!(
        registry
            .prepare(&retained_missing, ("auth-control", "deployment"), &[8; 32])
            .is_err()
    );

    let mut missing = configuration;
    missing.authorization_verifiers.clear();
    assert!(
        registry
            .prepare(&missing, ("auth-control", "deployment"), &[8; 32])
            .is_err()
    );
}
