use std::sync::{Arc, Mutex};

use axum::{Extension, Router, body::Body, http::Request, routing::get};
use tower::ServiceExt;

use acteon_core::{Action, PrincipalIdentity, PrincipalKind};
use acteon_executor::{
    GovernedProviderMediator, ProviderExecutionMediator, ProviderInvocation,
    ProviderInvocationOrigin,
};
use acteon_gateway::{CircuitBreakerConfig, GatewayBuilder};
use acteon_governance::{AuthorityCoordinator, CoordinatorLimits};
use acteon_provider::{DynProvider, LogProvider};
use acteon_rules::ir::{
    expr::Expr,
    rule::{Rule, RuleAction},
};
use acteon_server::{
    auth::{
        AuthProvider,
        api_key::hash_api_key,
        authority::AuthAuthority,
        config::{ApiKeyConfig, AuthFileConfig, AuthSettings, Grant},
        crypto::SecretString,
        middleware::AuthLayer,
        projection::{AuthenticatedExecutionConfiguration, ScopedCredentialBinding},
    },
    config::{AuthAuthorityConfig, ExecutionAuthorityConfig, ProviderConfig},
    execution_authority::{ExecutionProviderRegistry, RootExecutionRequest},
    provider_factory::StaticWebhook,
};
use acteon_state::StateStore;
use acteon_state_memory::{MemoryDistributedLock, MemoryStateStore};
use serde_json::json;

async fn authenticated_binding(provider: Arc<AuthProvider>) -> ScopedCredentialBinding {
    let saved = Arc::new(Mutex::new(None));
    let capture = saved.clone();
    let app = Router::new()
        .route(
            "/proof",
            get(
                move |Extension(proof): Extension<AuthenticatedExecutionConfiguration>| {
                    let capture = capture.clone();
                    async move {
                        *capture.lock().unwrap() = Some(proof.scope("prod", "acme").unwrap());
                    }
                },
            ),
        )
        .layer(AuthLayer::new(Some(provider)));
    let response = app
        .oneshot(
            Request::builder()
                .uri("/proof")
                .header("authorization", "Bearer maya-secret")
                .header("x-execution-policy", "forged")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    saved.lock().unwrap().take().unwrap()
}

fn configuration() -> ExecutionAuthorityConfig {
    serde_json::from_value(json!({"scopes": [{
        "namespace": "prod", "tenant": "acme",
        "publisher": {"id": "scope-publisher", "kind": "system"},
        "subjects": [{"id": "agent/maya", "kind": "agent"}],
        "routes": [{"provider": "incident", "action_type": "execute"}],
        "valid_from_ms": 0,
        "credential_limits": {"max_units": 5, "max_concurrent": 2, "deadline_ms": 4_102_444_800_000_i64},
        "root_max_units": 5, "root_max_concurrent": 1, "root_lifetime_ms": 60000
    }]})).unwrap()
}

fn webhook() -> StaticWebhook {
    let config: ProviderConfig = toml::from_str(
        "name = 'incident'\ntype = 'webhook'\nurl = 'https://example.com/incident'\n",
    )
    .unwrap();
    StaticWebhook::build(&config, None).unwrap()
}

fn registry() -> (ExecutionProviderRegistry, Arc<dyn DynProvider>) {
    let factory = webhook();
    let actual = factory.provider();
    let mut registry = ExecutionProviderRegistry::default();
    registry.register(actual.clone(), Some(factory)).unwrap();
    (registry, actual)
}

#[allow(clippy::too_many_lines)] // One authenticated admission and policy-transition contract.
async fn root_policy_contract(state: Arc<dyn StateStore>, peer: Arc<dyn StateStore>) {
    let (registry, actual) = registry();
    let mut config = configuration();
    let original = registry
        .prepare(&config, ("auth-control", "deployment"), &[8; 32])
        .unwrap();
    let control = AuthorityCoordinator::initialize(
        state.clone(),
        "auth-control",
        "deployment",
        CoordinatorLimits::default(),
    )
    .await
    .unwrap();
    let scope = AuthorityCoordinator::initialize(
        state.clone(),
        "prod",
        "acme",
        CoordinatorLimits::default(),
    )
    .await
    .unwrap();
    let authority = AuthAuthority::new(
        control,
        &AuthAuthorityConfig {
            namespace: "auth-control".into(),
            tenant: "deployment".into(),
            source_id: "deployment-auth".into(),
            bootstrap: false,
        },
        SecretString::new("shared-security-fingerprint-key-32-bytes".into()),
    )
    .unwrap();
    let mut auth = AuthFileConfig {
        authority_revision: Some(1),
        settings: AuthSettings {
            jwt_secret: SecretString::new("jwt-signing-key-at-least-32-bytes".into()),
            jwt_expiry_seconds: 3600,
        },
        users: Vec::new(),
        api_keys: vec![ApiKeyConfig {
            scope: acteon_core::TenantContext::new("prod", "acme"),
            authority_id: Some("credential/maya".into()),
            name: "maya".into(),
            principal: Some(config.scopes[0].subjects[0].clone()),
            key_hash: SecretString::new(hash_api_key("maya-secret").into()),
            role: "executor".into(),
            grants: vec![Grant {
                namespaces: vec!["prod".into()],
                tenants: vec!["acme".into()],
                providers: vec!["incident".into()],
                actions: vec!["execute".into()],
                agent_id: None,
            }],
        }],
    };
    let authority = Arc::new(authority);
    let projector = Arc::new(original[0].projector(scope.clone()).await.unwrap());
    let provider = Arc::new(
        AuthProvider::new_with_scope_projection(
            &auth,
            state.clone(),
            authority.clone(),
            vec![projector],
        )
        .await
        .unwrap(),
    );
    let old_binding = authenticated_binding(provider).await;
    let now = chrono::Utc::now().timestamp_millis();
    original[0]
        .verify_authenticated_scope(&old_binding, &scope, now)
        .await
        .unwrap();
    let contexts = acteon_governance::context::TrustedContextStore::new(
        state.clone(),
        scope.clone(),
        "test-execution".into(),
        "key-v1".into(),
        vec![
            acteon_governance::context::ContextSigningKey::new("key-v1".into(), vec![9; 32])
                .unwrap(),
        ],
    )
    .unwrap();
    let clock = acteon_time::SystemClock::default();
    let action = Action::new(
        "prod",
        "acme",
        "incident",
        "execute",
        json!({"incident": 42}),
    );
    let request = |authentication, permits| RootExecutionRequest {
        admission_key: "incident-42",
        handle: acteon_governance::context::ExecutionContextHandle::new(),
        execution_id: uuid::Uuid::new_v4(),
        action: &action,
        selected: &actual,
        authentication,
        permits,
    };
    assert!(
        original[0]
            .capture_root(request(&old_binding, &[]), &scope, &contexts, &clock)
            .await
            .is_err()
    );
    assert!(scope.snapshot().await.unwrap().roots.is_empty());
    let effect = original[0].catalog().definitions("prod", "acme")[0]
        .effect
        .clone();
    let limits = config.scopes[0].credential_limits.clone();
    let ceiling = acteon_governance::permit::PermitIssuanceCeiling {
        issuer: config.scopes[0].publisher.clone(),
        subjects: config.scopes[0].subjects.clone(),
        effects: vec![effect.clone()],
        valid_from_ms: 0,
        limits: limits.clone(),
    };
    scope
        .publish_permit(
            "issue-root-permit",
            acteon_governance::permit::ExecutionPermit {
                id: "maya-incident".into(),
                revision: 1,
                subject: config.scopes[0].subjects[0].clone(),
                effects: vec![effect],
                valid_from_ms: 0,
                limits,
            },
            0,
            &ceiling,
            &scope.snapshot().await.unwrap().stamp(),
            "explicit test issuance",
            now,
        )
        .await
        .unwrap();
    let permits = [acteon_governance::permit::PermitReference {
        id: "maya-incident".into(),
        accepted_revision: 1,
    }];
    let admitted = original[0]
        .capture_root(request(&old_binding, &permits), &scope, &contexts, &clock)
        .await
        .unwrap();
    assert_eq!(admitted.principal(), &config.scopes[0].subjects[0]);
    assert_eq!(
        admitted.credential_authority(),
        Some(old_binding.credential_reference())
    );
    assert_eq!(scope.snapshot().await.unwrap().roots.len(), 1);
    let peer_scope = AuthorityCoordinator::connect(peer.clone(), "prod", "acme")
        .await
        .unwrap();
    let peer_contexts = acteon_governance::context::TrustedContextStore::new(
        peer,
        peer_scope.clone(),
        "test-execution".into(),
        "key-v1".into(),
        vec![
            acteon_governance::context::ContextSigningKey::new("key-v1".into(), vec![9; 32])
                .unwrap(),
        ],
    )
    .unwrap();
    let replayed = original[0]
        .capture_root(
            request(&old_binding, &permits),
            &peer_scope,
            &peer_contexts,
            &clock,
        )
        .await
        .unwrap();
    assert_eq!(admitted.reference().unwrap(), replayed.reference().unwrap());
    assert_eq!(admitted.deadline_ms(), replayed.deadline_ms());
    let invocation_authority = original[0]
        .capture_provider_authority(request(&old_binding, &permits), &scope, &contexts, &clock)
        .await
        .unwrap();

    let before = serde_json::to_value(scope.snapshot().await.unwrap()).unwrap();
    config.scopes[0].root_max_units = 4;
    let changed = registry
        .prepare(&config, ("auth-control", "deployment"), &[8; 32])
        .unwrap();
    let changed_projector = changed[0].projector(scope.clone()).await.unwrap();
    assert!(
        changed_projector
            .publish(&authority, &auth, 2)
            .await
            .is_err()
    );
    assert_eq!(
        serde_json::to_value(scope.snapshot().await.unwrap()).unwrap(),
        before
    );
    auth.authority_revision = Some(2);
    let provider = Arc::new(
        AuthProvider::new_with_scope_projection(
            &auth,
            state.clone(),
            authority,
            vec![Arc::new(changed_projector)],
        )
        .await
        .unwrap(),
    );
    let new_binding = authenticated_binding(provider).await;
    // Original references cannot be refreshed after a source transition.
    assert!(
        original[0]
            .verify_authenticated_scope(&old_binding, &scope, now)
            .await
            .is_err()
    );
    assert!(
        original[0]
            .capture_root(request(&new_binding, &permits), &scope, &contexts, &clock)
            .await
            .is_err()
    );
    assert_eq!(scope.snapshot().await.unwrap().roots.len(), 1);
    // Fresh authentication does not authorize an old runtime's larger root.
    assert!(
        original[0]
            .verify_authenticated_scope(&new_binding, &scope, now)
            .await
            .is_err()
    );
    changed[0]
        .verify_authenticated_scope(&new_binding, &scope, now)
        .await
        .unwrap();
    assert!(
        changed[0]
            .capture_root(request(&old_binding, &permits), &scope, &contexts, &clock)
            .await
            .is_err()
    );
    let mut new_request = request(&new_binding, &permits);
    new_request.admission_key = "incident-42-next-operation";
    let new_root = changed[0]
        .capture_root(new_request, &scope, &contexts, &clock)
        .await
        .unwrap();
    let snapshot = scope.snapshot().await.unwrap();
    assert_eq!(snapshot.roots.len(), 2);
    assert_eq!(
        snapshot.roots[&new_root.execution_id().to_string()]
            .limits
            .max_units,
        4
    );
    // Admission from the original private authentication proof cannot bypass
    // subsequent credential revocation at the actual provider gate.
    let credential_revision = scope.snapshot().await.unwrap().credentials
        [&old_binding.credential_reference().id]
        .authority
        .ceiling
        .revision;
    scope
        .change(
            "stop-original-credential",
            acteon_governance::AuthorityChange::RevokeCredential {
                credential_id: old_binding.credential_reference().id.clone(),
                expected_revision: credential_revision,
            },
            "operator",
            "stop execution",
        )
        .await
        .unwrap();
    let driver = acteon_executor::governed::GovernedProviderExecutor::new(
        state,
        scope.clone(),
        Arc::new(contexts),
        original[0]
            .catalog()
            .resolve(&action, &actual)
            .unwrap()
            .clone(),
        acteon_executor::ExecutorConfig::default(),
        Arc::new(clock),
        None,
    )
    .unwrap();
    let mediator = GovernedProviderMediator::new(vec![driver]).unwrap();
    let outcome = mediator
        .execute(ProviderInvocation {
            action: &action,
            selected: &actual,
            context: None,
            origin: ProviderInvocationOrigin::Dispatch,
            authority: Some(&invocation_authority),
        })
        .await;
    let acteon_core::ActionOutcome::Failed(error) = outcome else {
        panic!("revoked credential executed a provider");
    };
    assert_eq!(error.code, "GOVERNED_EXECUTION_REFUSED");
    let snapshot = scope.snapshot().await.unwrap();
    assert!(snapshot.starts.is_empty());
    assert_eq!(
        snapshot.roots[&admitted.execution_id().to_string()].spent_units,
        0
    );
}

#[cfg(any(feature = "redis", feature = "postgres", feature = "dynamodb"))]
async fn scope_upgrade_cli_contract(state: Arc<dyn StateStore>, backend: &str) {
    use acteon_governance::ScopePurpose;
    let (key, incarnation) = legacy_control_fixture(&state).await;
    let before = state.get_versioned(&key).await.unwrap();
    let path = std::env::temp_dir().join(format!("acteon-cutover-{}.toml", uuid::Uuid::new_v4()));
    std::fs::write(&path, format!("[state]\n{backend}\n")).unwrap();
    let invoke = |digest: Option<&str>| {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_acteon-server"));
        command.arg("--config").arg(&path).args([
            "scope-upgrade",
            "--namespace",
            "legacy-control",
            "--tenant",
            "cutover",
            "--purpose",
            "authentication-control",
            "--source-id",
            "legacy-auth",
            "--actor",
            "operator",
            "--reason",
            "reviewed cutover",
        ]);
        if let Some(digest) = digest {
            command.args(["--review-digest", digest]);
        }
        command.output().unwrap()
    };
    let preview = invoke(None);
    assert!(
        preview.status.success(),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(report["status"], "preview");
    assert_eq!(report["plan"]["from_protocol"], 7);
    assert_eq!(state.get_versioned(&key).await.unwrap(), before);
    let refused = invoke(Some("unreviewed"));
    assert!(!refused.status.success());
    assert_eq!(state.get_versioned(&key).await.unwrap(), before);
    let applied = invoke(Some(report["plan"]["review_digest"].as_str().unwrap()));
    assert!(
        applied.status.success(),
        "{}",
        String::from_utf8_lossy(&applied.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&applied.stdout).unwrap();
    assert_eq!(report["status"], "applied");
    let migrated = AuthorityCoordinator::connect(state, "legacy-control", "cutover")
        .await
        .unwrap()
        .snapshot()
        .await
        .unwrap();
    assert_eq!(
        migrated.purpose,
        ScopePurpose::AuthenticationControl {
            source_id: "legacy-auth".into()
        }
    );
    assert_eq!(migrated.incarnation, incarnation);
    assert_eq!(migrated.credential_configurations.len(), 1);
    assert_eq!(migrated.changes.len(), 2);
    std::fs::remove_file(path).unwrap();
}

#[cfg(any(feature = "redis", feature = "postgres", feature = "dynamodb"))]
async fn legacy_control_fixture(state: &Arc<dyn StateStore>) -> (acteon_state::StateKey, String) {
    use acteon_core::{ResourceKind, ResourceRef};
    use acteon_governance::{
        RootBudgetLimits, configuration::CredentialConfiguration, context::AcceptedEffect,
        permit::PermitIssuanceCeiling,
    };
    use acteon_state::{KeyKind, StateKey};
    let coordinator = AuthorityCoordinator::initialize(
        state.clone(),
        "legacy-control",
        "cutover",
        CoordinatorLimits::default(),
    )
    .await
    .unwrap();
    let ceiling = PermitIssuanceCeiling {
        issuer: PrincipalIdentity::new("legacy-publisher", PrincipalKind::System).unwrap(),
        subjects: vec![PrincipalIdentity::new("operator", PrincipalKind::Human).unwrap()],
        effects: vec![AcceptedEffect {
            operation: "auth.configuration.publish".into(),
            resources: vec![
                ResourceRef::new(
                    ResourceKind::ExternalService,
                    "legacy-control",
                    "cutover",
                    "auth-source",
                )
                .unwrap(),
            ],
        }],
        valid_from_ms: 0,
        limits: RootBudgetLimits {
            max_units: 1,
            max_concurrent: 1,
            deadline_ms: i64::MAX,
        },
    };
    coordinator
        .publish_credential_configuration(
            "legacy-publication",
            &CredentialConfiguration {
                source_id: "legacy-auth".into(),
                revision: 1,
                configuration_fingerprint: "a".repeat(64),
                credentials: vec![],
            },
            0,
            &ceiling,
            &coordinator.snapshot().await.unwrap().stamp(),
            "original publication",
            1,
        )
        .await
        .unwrap();
    let mut legacy = serde_json::to_value(coordinator.snapshot().await.unwrap()).unwrap();
    legacy["schema_version"] = 7.into();
    legacy.as_object_mut().unwrap().remove("workforce");
    legacy.as_object_mut().unwrap().remove("agent_registry");
    legacy.as_object_mut().unwrap().remove("budget_parents");
    legacy.as_object_mut().unwrap().remove("federation_trusts");
    legacy.as_object_mut().unwrap().remove("federation_imports");
    legacy.as_object_mut().unwrap().remove("purpose");
    let key = StateKey::new(
        "legacy-control",
        "cutover",
        KeyKind::Custom(acteon_governance::COORDINATOR_KIND.into()),
        "authority",
    );
    state.set(&key, &legacy.to_string(), None).await.unwrap();
    (key, legacy["incarnation"].as_str().unwrap().into())
}

struct DispatchFixture {
    prepared: acteon_server::execution_authority::PreparedExecutionScope,
    coordinator: AuthorityCoordinator,
    contexts: Arc<acteon_governance::context::TrustedContextStore>,
    binding: ScopedCredentialBinding,
    permits: Vec<acteon_governance::permit::PermitReference>,
    gateway: acteon_gateway::Gateway,
    clock: Arc<acteon_time::SystemClock>,
}
#[allow(clippy::too_many_lines)] // One complete private-authentication/permit/runtime fixture.
async fn dispatch_fixture(url: &str, rule: Option<RuleAction>, fallback: bool) -> DispatchFixture {
    let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let factory = StaticWebhook::build(
        &toml::from_str(&format!(
            "name = 'incident'\ntype = 'webhook'\nurl = '{url}'\ninternal_hosts = ['127.0.0.1']"
        ))
        .unwrap(),
        None,
    )
    .unwrap();
    let actual = factory.provider();
    let mut registry = ExecutionProviderRegistry::default();
    registry.register(actual.clone(), Some(factory)).unwrap();
    let prepared = registry
        .prepare(&configuration(), ("auth-control", "deployment"), &[8; 32])
        .unwrap()
        .pop()
        .unwrap();
    let coordinator = AuthorityCoordinator::initialize(
        state.clone(),
        "prod",
        "acme",
        CoordinatorLimits::default(),
    )
    .await
    .unwrap();
    let control = AuthorityCoordinator::initialize(
        state.clone(),
        "auth-control",
        "deployment",
        CoordinatorLimits::default(),
    )
    .await
    .unwrap();
    let authority = Arc::new(
        AuthAuthority::new(
            control,
            &AuthAuthorityConfig {
                namespace: "auth-control".into(),
                tenant: "deployment".into(),
                source_id: "deployment-auth".into(),
                bootstrap: false,
            },
            SecretString::new("shared-security-fingerprint-key-32-bytes".into()),
        )
        .unwrap(),
    );
    let projector = Arc::new(prepared.projector(coordinator.clone()).await.unwrap());
    let auth = AuthFileConfig {
        authority_revision: Some(1),
        settings: AuthSettings {
            jwt_secret: SecretString::new("jwt-signing-key-at-least-32-bytes".into()),
            jwt_expiry_seconds: 3600,
        },
        users: Vec::new(),
        api_keys: vec![ApiKeyConfig {
            scope: acteon_core::TenantContext::new("prod", "acme"),
            authority_id: Some("credential/maya".into()),
            name: "maya".into(),
            principal: Some(prepared.declaration().subjects[0].clone()),
            key_hash: SecretString::new(hash_api_key("maya-secret").into()),
            role: "executor".into(),
            grants: vec![Grant {
                namespaces: vec!["prod".into()],
                tenants: vec!["acme".into()],
                providers: vec!["incident".into()],
                actions: vec!["execute".into()],
                agent_id: None,
            }],
        }],
    };
    let binding = authenticated_binding(Arc::new(
        AuthProvider::new_with_scope_projection(&auth, state.clone(), authority, vec![projector])
            .await
            .unwrap(),
    ))
    .await;
    let effect = prepared.catalog().definitions("prod", "acme")[0]
        .effect
        .clone();
    let issuance = acteon_governance::permit::PermitIssuanceCeiling {
        issuer: prepared.declaration().publisher.clone(),
        subjects: prepared.declaration().subjects.clone(),
        effects: vec![effect.clone()],
        valid_from_ms: 0,
        limits: prepared.declaration().credential_limits.clone(),
    };
    let clock = Arc::new(acteon_time::SystemClock::default());
    coordinator
        .publish_permit(
            "issue-dispatch",
            acteon_governance::permit::ExecutionPermit {
                id: "dispatch-permit".into(),
                revision: 1,
                subject: prepared.declaration().subjects[0].clone(),
                effects: vec![effect],
                valid_from_ms: 0,
                limits: issuance.limits.clone(),
            },
            0,
            &issuance,
            &coordinator.snapshot().await.unwrap().stamp(),
            "test admission",
            chrono::Utc::now().timestamp_millis(),
        )
        .await
        .unwrap();
    let contexts = Arc::new(
        acteon_governance::context::TrustedContextStore::new(
            state.clone(),
            coordinator.clone(),
            "dispatch-test".into(),
            "k1".into(),
            vec![
                acteon_governance::context::ContextSigningKey::new("k1".into(), vec![9; 32])
                    .unwrap(),
            ],
        )
        .unwrap(),
    );
    let action = Action::new("prod", "acme", "incident", "execute", json!({}));
    let driver = acteon_executor::governed::GovernedProviderExecutor::new(
        state.clone(),
        coordinator.clone(),
        contexts.clone(),
        prepared
            .catalog()
            .resolve(&action, &actual)
            .unwrap()
            .clone(),
        acteon_executor::ExecutorConfig::default(),
        clock.clone(),
        None,
    )
    .unwrap();
    let mut builder = GatewayBuilder::new()
        .state(state)
        .lock(Arc::new(MemoryDistributedLock::new()))
        .provider(actual)
        .provider(Arc::new(LogProvider::new("log")))
        .provider_execution_mediator(Arc::new(
            GovernedProviderMediator::new(vec![driver]).unwrap(),
        ))
        .external_url("https://city.example.com");
    if let Some(rule) = rule {
        builder = builder.rules(vec![Rule::new("dispatch-policy", Expr::Bool(true), rule)]);
    }
    if fallback {
        builder = builder.circuit_breaker_provider(
            "log",
            CircuitBreakerConfig {
                failure_threshold: 1,
                fallback_provider: Some("incident".into()),
                ..CircuitBreakerConfig::default()
            },
        );
    }
    let gateway = builder.build().unwrap();
    if fallback {
        gateway
            .circuit_breakers()
            .unwrap()
            .get("log")
            .unwrap()
            .record_failure()
            .await;
    }
    DispatchFixture {
        prepared,
        coordinator,
        contexts,
        binding,
        clock,
        gateway,
        permits: vec![acteon_governance::permit::PermitReference {
            id: "dispatch-permit".into(),
            accepted_revision: 1,
        }],
    }
}

async fn authenticated_workforce_contract(state: Arc<dyn StateStore>, peer: Arc<dyn StateStore>) {
    use acteon_core::{
        AgentOwnership, RepresentedParty, TeamRef, WorkforceReference, WorkforceTeam,
    };
    use acteon_governance::context::{
        ContextSigningKey, ExecutionContextHandle, TrustedContextStore,
    };
    use acteon_governance::permit::{ExecutionPermit, PermitReference, PermittedAttempt};
    use acteon_governance::workforce::{
        RepresentationMandate, WorkforceManagementAuthorization, WorkforceManagementCeiling,
        WorkforceMutation,
    };
    use acteon_governance::{CoordinationError, RootBudgetLimits};
    let (registry, actual) = registry();
    let config = configuration();
    let original = registry
        .prepare(&config, ("auth-control", "deployment"), &[8; 32])
        .unwrap();
    let control = AuthorityCoordinator::initialize(
        state.clone(),
        "auth-control",
        "deployment",
        CoordinatorLimits::default(),
    )
    .await
    .unwrap();
    let scope = AuthorityCoordinator::initialize(
        state.clone(),
        "prod",
        "acme",
        CoordinatorLimits::default(),
    )
    .await
    .unwrap();
    let authority = AuthAuthority::new(
        control,
        &AuthAuthorityConfig {
            namespace: "auth-control".into(),
            tenant: "deployment".into(),
            source_id: "deployment-auth".into(),
            bootstrap: false,
        },
        SecretString::new("shared-security-fingerprint-key-32-bytes".into()),
    )
    .unwrap();
    let auth = AuthFileConfig {
        authority_revision: Some(1),
        settings: AuthSettings {
            jwt_secret: SecretString::new("jwt-signing-key-at-least-32-bytes".into()),
            jwt_expiry_seconds: 3600,
        },
        users: Vec::new(),
        api_keys: vec![ApiKeyConfig {
            scope: acteon_core::TenantContext::new("prod", "acme"),
            authority_id: Some("credential/maya".into()),
            name: "maya".into(),
            principal: Some(config.scopes[0].subjects[0].clone()),
            key_hash: SecretString::new(hash_api_key("maya-secret").into()),
            role: "executor".into(),
            grants: vec![Grant {
                namespaces: vec!["prod".into()],
                tenants: vec!["acme".into()],
                providers: vec!["incident".into()],
                actions: vec!["execute".into()],
                agent_id: None,
            }],
        }],
    };
    let authority = Arc::new(authority);
    let projector = Arc::new(original[0].projector(scope.clone()).await.unwrap());
    let provider = Arc::new(
        AuthProvider::new_with_scope_projection(
            &auth,
            state.clone(),
            authority.clone(),
            vec![projector],
        )
        .await
        .unwrap(),
    );
    let old_binding = authenticated_binding(provider).await;

    let actor = config.scopes[0].subjects[0].clone();
    let manager = PrincipalIdentity::new("workforce-manager", PrincipalKind::Human).unwrap();
    let team = TeamRef::new("prod", "acme", "reliability").unwrap();
    let effect = original[0].catalog().definitions("prod", "acme")[0]
        .effect
        .clone();
    let limits = RootBudgetLimits {
        max_units: 5,
        max_concurrent: 1,
        deadline_ms: 4_102_444_800_000,
    };
    let ceiling = WorkforceManagementCeiling {
        actor: manager,
        teams: vec![team.clone()],
        principals: vec![actor.clone()],
        job_classes: vec!["execute".into()],
        effects: vec![effect.clone()],
        valid_from_ms: 0,
        limits: limits.clone(),
        can_manage_roster: true,
        can_issue_mandates: true,
        can_issue_permits: true,
    };
    let clock = acteon_time::SystemClock::default();
    let mandate_ref = WorkforceReference {
        id: "standing-investigation".into(),
        accepted_revision: 1,
    };
    let grant_deadline = chrono::Utc::now().timestamp_millis() + 30_000;
    let mandate = RepresentationMandate {
        id: mandate_ref.id.clone(),
        revision: 1,
        represented: RepresentedParty::Team { team: team.clone() },
        actor: actor.clone(),
        job_class: "execute".into(),
        eligible_initiators: vec![actor.clone()],
        ownership: Some(WorkforceReference {
            id: actor.id().into(),
            accepted_revision: 1,
        }),
        dependencies: vec![],
        effects: vec![effect.clone()],
        valid_from_ms: 0,
        limits: RootBudgetLimits {
            max_units: 2,
            max_concurrent: 1,
            deadline_ms: grant_deadline,
        },
    };
    let permit = ExecutionPermit {
        id: "standing-investigation-permit".into(),
        revision: 1,
        subject: actor.clone(),
        effects: vec![effect.clone()],
        valid_from_ms: 0,
        limits: RootBudgetLimits {
            max_units: 1,
            max_concurrent: 1,
            deadline_ms: grant_deadline,
        },
    };
    let mutations = vec![
        WorkforceMutation::PutTeam {
            team: WorkforceTeam {
                team: team.clone(),
                revision: 1,
                name: "Reliability".into(),
            },
        },
        WorkforceMutation::PutOwnership {
            ownership: AgentOwnership {
                agent: actor.clone(),
                revision: 1,
                owner: RepresentedParty::Team { team: team.clone() },
            },
        },
        WorkforceMutation::PutMandate { mandate },
        WorkforceMutation::PublishRepresentedPermit {
            permit: permit.clone(),
            mandate: mandate_ref.clone(),
        },
    ];
    for (index, mutation) in mutations.into_iter().enumerate() {
        scope
            .change_workforce(
                &format!("setup-{index}"),
                mutation,
                "reviewed",
                WorkforceManagementAuthorization {
                    ceiling: &ceiling,
                    evaluated_authority: &scope.snapshot().await.unwrap().stamp(),
                    clock: &clock,
                },
            )
            .await
            .unwrap();
    }
    let contexts = TrustedContextStore::new(
        state.clone(),
        scope.clone(),
        "test-execution".into(),
        "key-v1".into(),
        vec![ContextSigningKey::new("key-v1".into(), vec![9; 32]).unwrap()],
    )
    .unwrap();
    let action = Action::new(
        "prod",
        "acme",
        "incident",
        "execute",
        json!({
            "initiator": {"id": "another-human", "kind": "human"},
            "represented": {"kind": "team", "team": "release"},
            "job_class": "override", "mandate": "forged"
        }),
    );
    let permits = vec![PermitReference {
        id: permit.id,
        accepted_revision: 1,
    }];
    let request = || RootExecutionRequest {
        admission_key: "represented-incident",
        handle: ExecutionContextHandle::new(),
        execution_id: uuid::Uuid::new_v4(),
        action: &action,
        selected: &actual,
        authentication: &old_binding,
        permits: &permits,
    };
    let admitted = original[0]
        .capture_root(request(), &scope, &contexts, &clock)
        .await
        .unwrap();
    assert_eq!(admitted.principal(), &actor);
    let accepted_limits = scope.snapshot().await.unwrap().roots
        [&admitted.execution_id().to_string()]
        .limits
        .clone();
    assert_eq!(accepted_limits.max_units, 1);
    assert_eq!(accepted_limits.max_concurrent, 1);
    assert_eq!(accepted_limits.deadline_ms, grant_deadline);
    let peer_contexts = TrustedContextStore::new(
        peer.clone(),
        AuthorityCoordinator::connect(peer, "prod", "acme")
            .await
            .unwrap(),
        "test-execution".into(),
        "key-v1".into(),
        vec![ContextSigningKey::new("key-v1".into(), vec![9; 32]).unwrap()],
    )
    .unwrap();
    let recovered = peer_contexts
        .recover_reference(
            &admitted.reference().unwrap(),
            chrono::Utc::now().timestamp_millis(),
        )
        .await
        .unwrap();
    assert_eq!(recovered.representation(), admitted.representation());
    let represented = admitted.representation().unwrap();
    assert_eq!(represented.initiator, actor);
    assert_eq!(represented.represented, RepresentedParty::Team { team });
    assert_eq!(represented.job_class, "execute");
    assert_eq!(represented.mandate, mandate_ref);
    let retry = original[0]
        .capture_root(request(), &scope, &contexts, &clock)
        .await
        .unwrap();
    assert_eq!(retry.execution_id(), admitted.execution_id());
    assert_eq!(retry.representation(), admitted.representation());
    assert_eq!(
        scope.snapshot().await.unwrap().roots[&retry.execution_id().to_string()].limits,
        accepted_limits
    );
    assert_eq!(scope.snapshot().await.unwrap().roots.len(), 1);
    scope
        .change_workforce(
            "revoke-mandate",
            WorkforceMutation::RevokeMandate {
                id: mandate_ref.id,
                expected_revision: 1,
            },
            "withdraw standing duty",
            WorkforceManagementAuthorization {
                ceiling: &ceiling,
                evaluated_authority: &scope.snapshot().await.unwrap().stamp(),
                clock: &clock,
            },
        )
        .await
        .unwrap();
    assert!(
        original[0]
            .capture_root(request(), &scope, &contexts, &clock)
            .await
            .is_err()
    );
    let digest = acteon_executor::governed::governed_provider_input_digest(&action).unwrap();
    assert!(matches!(
        scope
            .register_permitted_attempt(PermittedAttempt {
                id: "after-revocation",
                context: &admitted,
                permits: &permits,
                effect: &effect,
                request_digest: &digest,
                units: 1,
                clock: &clock,
            })
            .await,
        Err(CoordinationError::Restricted)
    ));
    assert_eq!(
        scope.snapshot().await.unwrap().roots[&admitted.execution_id().to_string()].spent_units,
        0
    );
}

#[allow(clippy::too_many_lines)] // One private authentication, replay and revocation contract.
async fn authenticated_chain_root_contract(state: Arc<dyn StateStore>, peer: Arc<dyn StateStore>) {
    use acteon_governance::context::ExecutionContextHandle;
    use acteon_governance::permit::PermitReference;
    use acteon_server::execution_authority::{
        ExecutionAuthorityRuntime, ExecutionRuntimeDependencies, RootPlanRequest,
    };
    let (registry, _) = registry();
    let mut config = configuration();
    config.scopes[0].bootstrap = true;
    let actor = config.scopes[0].subjects[0].clone();
    config.scopes[0]
        .chains
        .push(acteon_server::config::ExecutionChainDeclaration {
            name: "diagnose".into(),
            subjects: vec![actor.clone()],
        });
    config.scopes[0].permits = serde_json::from_value(json!([
        {"id":"provider-only", "revision":1,"subject":actor,"routes":config.scopes[0].routes,
            "valid_from_ms":0,"limits":config.scopes[0].credential_limits},
        {"id":"complete-plan", "revision":1,"subject":actor,"routes":config.scopes[0].routes,
            "chains":["diagnose"],"valid_from_ms":0,"limits":config.scopes[0].credential_limits}
    ]))
    .unwrap();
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
    let control = AuthorityCoordinator::initialize(
        state.clone(),
        "auth-control",
        "deployment",
        CoordinatorLimits::default(),
    )
    .await
    .unwrap();
    let authority = Arc::new(
        AuthAuthority::new(
            control,
            &AuthAuthorityConfig {
                namespace: "auth-control".into(),
                tenant: "deployment".into(),
                source_id: "deployment-auth".into(),
                bootstrap: false,
            },
            SecretString::new("shared-security-fingerprint-key-32-bytes".into()),
        )
        .unwrap(),
    );
    let mut auth = AuthFileConfig {
        authority_revision: Some(1),
        settings: AuthSettings {
            jwt_secret: SecretString::new("jwt-signing-key-at-least-32-bytes".into()),
            jwt_expiry_seconds: 3600,
        },
        users: vec![],
        api_keys: vec![ApiKeyConfig {
            scope: acteon_core::TenantContext::new("prod", "acme"),
            authority_id: Some("credential/maya".into()),
            name: "maya".into(),
            principal: Some(actor.clone()),
            key_hash: SecretString::new(hash_api_key("maya-secret").into()),
            role: "executor".into(),
            grants: vec![Grant {
                namespaces: vec!["prod".into()],
                tenants: vec!["acme".into()],
                providers: vec!["incident".into()],
                actions: vec!["execute".into()],
                agent_id: None,
            }],
        }],
    };
    // Explicit chain subject bounds still require a dispatch-capable role and
    // a matching authenticated scope; unrelated credential grants cannot widen it.
    for variation in 0..2 {
        let role = auth.api_keys[0].role.clone();
        let namespaces = auth.api_keys[0].grants[0].namespaces.clone();
        if variation == 0 {
            auth.api_keys[0].role = "viewer".into();
        } else {
            auth.api_keys[0].grants[0].namespaces = vec!["other".into()];
            auth.api_keys[0].scope.namespace = "other".into();
        }
        let projection = runtime.projectors()[0].project(&authority, &auth).unwrap();
        auth.api_keys[0].role = role;
        auth.api_keys[0].scope.namespace = namespaces[0].clone();
        auth.api_keys[0].grants[0].namespaces = namespaces;
        assert!(projection.credentials.iter().all(|credential| {
            credential
                .ceiling
                .effects
                .iter()
                .all(|effect| effect.operation != "chain.start")
        }));
    }
    let auth_provider = Arc::new(
        AuthProvider::new_with_scope_projection(
            &auth,
            state.clone(),
            authority,
            runtime.projectors(),
        )
        .await
        .unwrap(),
    );
    let binding = authenticated_binding(auth_provider).await;
    runtime.publish_deployment_permits(None).await.unwrap();
    let scope = AuthorityCoordinator::connect(state.clone(), "prod", "acme")
        .await
        .unwrap();
    let definitions = std::collections::BTreeMap::from([(
        "diagnose".into(),
        acteon_core::ChainConfig::new("diagnose")
            .with_step(acteon_core::ChainStepConfig::new(
                "metrics",
                "incident",
                "execute",
                json!({"source":"metrics"}),
            ))
            .with_step(acteon_core::ChainStepConfig::new(
                "logs",
                "incident",
                "execute",
                json!({"source":"logs"}),
            )),
    )]);
    let action = Action::new(
        "prod",
        "acme",
        "incident",
        "execute",
        json!({"incident":42}),
    );
    let only_provider = [PermitReference {
        id: "provider-only".into(),
        accepted_revision: 1,
    }];
    let complete = [PermitReference {
        id: "complete-plan".into(),
        accepted_revision: 1,
    }];
    let request = |permits| RootPlanRequest {
        admission_key: "plan/incident-42",
        handle: ExecutionContextHandle::new(),
        execution_id: uuid::Uuid::new_v4(),
        action: &action,
        entry: "diagnose",
        definitions: &definitions,
        authentication: &binding,
        permits,
    };
    let job_id = uuid::Uuid::new_v4();
    assert!(
        runtime
            .admit_chain_job(uuid::Uuid::nil(), request(&complete))
            .await
            .is_err()
    );
    assert!(scope.snapshot().await.unwrap().roots.is_empty());
    assert!(
        runtime
            .admit_chain_job(job_id, request(&only_provider))
            .await
            .is_err()
    );
    assert!(scope.snapshot().await.unwrap().roots.is_empty());
    let accepted = runtime
        .admit_chain_job(job_id, request(&complete))
        .await
        .unwrap();
    let replay = runtime
        .admit_chain_job(job_id, request(&complete))
        .await
        .unwrap();
    assert_eq!(
        accepted.root.reference().unwrap(),
        replay.root.reference().unwrap()
    );
    assert_eq!(accepted.root.principal(), &actor);
    let changed_candidate = runtime
        .admit_chain_job(
            job_id,
            RootPlanRequest {
                admission_key: "different-candidate-key",
                ..request(&complete)
            },
        )
        .await
        .unwrap();
    assert_eq!(
        changed_candidate.root.reference().unwrap(),
        accepted.root.reference().unwrap()
    );
    let mut restart_config = config.clone();
    restart_config.scopes[0].bootstrap = false;
    let restart_prepared = registry
        .prepare(&restart_config, ("auth-control", "deployment"), &[8; 32])
        .unwrap();
    let restarted = ExecutionAuthorityRuntime::install(
        &registry,
        restart_prepared,
        ExecutionRuntimeDependencies {
            state: peer,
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
    let recovered = restarted
        .recover_chain_job("prod", "acme", job_id)
        .await
        .unwrap();
    assert_eq!(
        recovered.root().reference().unwrap(),
        accepted.root.reference().unwrap()
    );
    assert_eq!(recovered.permits(), complete);
    assert_eq!(scope.snapshot().await.unwrap().roots.len(), 1);
    assert!(scope.snapshot().await.unwrap().starts.is_empty());
    assert!(
        runtime
            .recover_chain_job("prod", "other", job_id)
            .await
            .is_err()
    );
    let mut unapproved = definitions.clone();
    unapproved.insert(
        "nested".into(),
        acteon_core::ChainConfig::new("nested").with_step(acteon_core::ChainStepConfig::new(
            "extra",
            "incident",
            "execute",
            json!({}),
        )),
    );
    unapproved.get_mut("diagnose").unwrap().steps =
        vec![acteon_core::ChainStepConfig::new_sub_chain(
            "nested-step",
            "nested",
        )];
    assert!(
        runtime
            .admit_chain_job(
                uuid::Uuid::new_v4(),
                RootPlanRequest {
                    definitions: &unapproved,
                    ..request(&complete)
                }
            )
            .await
            .is_err()
    );
    let mut altered_action = action.clone();
    altered_action.payload = json!({"incident":999});
    assert!(
        runtime
            .admit_chain_job(
                job_id,
                RootPlanRequest {
                    action: &altered_action,
                    ..request(&complete)
                }
            )
            .await
            .is_err()
    );
    scope
        .change(
            "stop-plan-credential",
            acteon_governance::AuthorityChange::RevokeCredential {
                credential_id: binding.credential_reference().id.clone(),
                expected_revision: 1,
            },
            "operator",
            "stop plan admission",
        )
        .await
        .unwrap();
    assert!(
        runtime
            .admit_chain_job(job_id, request(&complete))
            .await
            .is_err()
    );
    // Revocation refuses fresh admission but does not erase historical evidence.
    assert_eq!(
        restarted
            .recover_chain_job("prod", "acme", job_id)
            .await
            .unwrap()
            .root()
            .reference()
            .unwrap(),
        accepted.root.reference().unwrap()
    );
    assert!(scope.snapshot().await.unwrap().starts.is_empty());
    assert_eq!(scope.snapshot().await.unwrap().roots.len(), 1);
}

fn agent_service_configuration() -> ExecutionAuthorityConfig {
    let mut config = configuration();
    let scope = &mut config.scopes[0];
    scope.bootstrap = true;
    let source = scope.subjects[0].clone();
    let recipient = PrincipalIdentity::new("agent/notifier", PrincipalKind::Agent).unwrap();
    scope.subjects.push(recipient.clone());
    let mut card = acteon_core::AgentCard::new("notifier", "prod", "acme", "Notifier", "1");
    card.skills.push(acteon_core::Skill::new("notify"));
    card.interfaces.push(acteon_core::AgentCardInterface {
        kind: "rest".into(),
        url: "https://agents.example/notifier".into(),
    });
    scope.agent_services = serde_json::from_value(json!([{
        "card":card,"principal":recipient,"skill":"notify","endpoint":"https://agents.example/notifier",
        "endpoint_id":"notifier-api","route":scope.routes[0],"recipient_key_env":"ACTEON_TEST_AGENT_RECIPIENT",
        "recipient_permits":[{"id":"worker-provider","accepted_revision":1}],
        "grants":[{"id":"maya-notifier","revision":1,"source":source,"source_permits":[{"id":"maya-service","accepted_revision":1}],
            "valid_from_ms":0,"limits":scope.credential_limits,"max_depth":4}]
    }])).unwrap();
    scope.permits = serde_json::from_value(json!([
        {"id":"maya-service","revision":1,"subject":source,"routes":[],"agents":["notifier"],"valid_from_ms":0,"limits":scope.credential_limits},
        {"id":"worker-provider","revision":1,"subject":recipient,"routes":scope.routes,"valid_from_ms":0,"limits":scope.credential_limits}
    ])).unwrap();
    config
}

fn agent_mesh_configuration() -> ExecutionAuthorityConfig {
    let mut config = agent_service_configuration();
    let scope = &mut config.scopes[0];
    let resolve_route: acteon_server::config::ExecutionRouteConfig =
        serde_json::from_value(json!({
            "provider":"incident", "action_type":"resolve"
        }))
        .unwrap();
    scope.routes.push(resolve_route.clone());
    let notifier = scope.agent_services[0].principal.clone();
    let resolver = PrincipalIdentity::new("agent/resolver", PrincipalKind::Agent).unwrap();
    scope.subjects.push(resolver.clone());
    let mut card = acteon_core::AgentCard::new("resolver", "prod", "acme", "Resolver", "1");
    card.skills.push(acteon_core::Skill::new("resolve"));
    card.interfaces.push(acteon_core::AgentCardInterface {
        kind: "rest".into(),
        url: "https://agents.example/resolver".into(),
    });
    scope.agent_services[0].onward_agents = vec!["resolver".into()];
    scope.agent_services.push(
        serde_json::from_value(json!({
            "card":card,"principal":resolver,"skill":"resolve",
            "endpoint":"https://agents.example/resolver","endpoint_id":"resolver-api",
            "route":resolve_route,"recipient_key_env":"ACTEON_TEST_RESOLVER_RECIPIENT",
            "recipient_permits":[{"id":"resolver-provider","accepted_revision":1}],
            "submission_capability":"verified_idempotent",
            "grants":[{"id":"notifier-resolver","revision":1,"source":notifier,
                "source_permits":[{"id":"worker-provider","accepted_revision":1}],
                "valid_from_ms":0,"limits":scope.credential_limits,"max_depth":4}]
        }))
        .unwrap(),
    );
    scope.permits[1].agents.push("resolver".into());
    scope.permits.push(
        serde_json::from_value(json!({
            "id":"resolver-provider","revision":1,"subject":resolver,
            "routes":[resolve_route],"valid_from_ms":0,"limits":scope.credential_limits
        }))
        .unwrap(),
    );
    config
}

mod chains_and_agent_mesh;
mod policy_and_admission;
