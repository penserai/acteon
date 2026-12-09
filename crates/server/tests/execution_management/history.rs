use super::*;

#[tokio::test]
async fn old_replica_cannot_manage_a_team_after_deployment_bounds_narrow() {
    let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let registry = registry();
    let original_config = workforce_config();
    let old = runtime(&registry, &original_config, state.clone()).await;
    let authority = authority(state.clone()).await;
    let mut tables = auth();
    let provider = Arc::new(
        AuthProvider::new_with_scope_projection(
            &tables,
            state.clone(),
            authority.clone(),
            old.projectors(),
        )
        .await
        .unwrap(),
    );
    let original = proof(provider).await;
    let mut narrowed = original_config.clone();
    narrowed.scopes[0].bootstrap = false;
    narrowed.scopes[0].managers[0]
        .workforce
        .as_mut()
        .unwrap()
        .teams = vec![acteon_core::TeamRef::new("prod", "acme", "release").unwrap()];
    let current = runtime(&registry, &narrowed, state.clone()).await;
    tables.authority_revision = Some(2);
    let provider = Arc::new(
        AuthProvider::new_with_scope_projection(
            &tables,
            state.clone(),
            authority,
            current.projectors(),
        )
        .await
        .unwrap(),
    );
    let now = proof(provider).await;
    for (runtime, authentication) in [(&old, &original), (&old, &now), (&current, &now)] {
        assert!(matches!(
            runtime
                .change_workforce(team_change("narrowed"), authentication)
                .await,
            Err(ManagementError::Forbidden)
        ));
    }
    assert_eq!(
        current
            .inspect_workforce("prod", "acme", &now)
            .await
            .unwrap()
            .management
            .teams[0]
            .id(),
        "release"
    );
    assert!(
        AuthorityCoordinator::connect(state, "prod", "acme")
            .await
            .unwrap()
            .snapshot()
            .await
            .unwrap()
            .workforce
            .teams
            .is_empty()
    );
}

#[tokio::test]
async fn history_read_requires_explicit_permission_and_current_private_authority() {
    let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let registry = registry();
    let denied_config = config();
    assert!(!denied_config.scopes[0].managers[0].can_read_history);
    // Omission preserves the original deployment-policy fingerprint.
    assert!(
        serde_json::to_value(&denied_config).unwrap()["scopes"][0]["managers"][0]
            .get("can_read_history")
            .is_none()
    );
    let denied = runtime(&registry, &denied_config, state.clone()).await;
    let authority = authority(state.clone()).await;
    let mut tables = auth();
    let provider =
        projected_auth_provider(&tables, state.clone(), authority.clone(), &denied).await;
    let original = proof(provider).await;
    let id = uuid::Uuid::new_v4();
    assert!(matches!(
        denied
            .inspect_provider_history("prod", "acme", id, &original)
            .await,
        Err(ManagementError::Forbidden)
    ));

    let mut allowed_config = config();
    allowed_config.scopes[0].bootstrap = false;
    let manager = &mut allowed_config.scopes[0].managers[0];
    manager.can_read_history = true;
    manager.can_issue_permits = false;
    manager.can_intervene = false;
    manager.routes.clear();
    let allowed = runtime(&registry, &allowed_config, state.clone()).await;
    tables.authority_revision = Some(2);
    let provider = projected_auth_provider(&tables, state.clone(), authority, &allowed).await;
    let read_proof = proof(provider.clone()).await;
    assert!(
        allowed
            .inspect_governance("prod", "acme", &read_proof)
            .await
            .unwrap()
            .management
            .can_read_history
    );
    let coordinator = AuthorityCoordinator::connect(state.clone(), "prod", "acme")
        .await
        .unwrap();
    let before = serde_json::to_value(coordinator.snapshot().await.unwrap()).unwrap();
    assert!(matches!(
        allowed
            .inspect_provider_history("prod", "acme", id, &read_proof)
            .await,
        Err(ManagementError::NotFound)
    ));
    assert!(matches!(
        allowed.intervene_governance(revoke(), &read_proof).await,
        Err(ManagementError::Forbidden)
    ));
    assert!(matches!(
        allowed
            .inspect_provider_history("prod", "another-tenant", id, &read_proof)
            .await,
        Err(ManagementError::Forbidden)
    ));
    assert!(matches!(
        allowed
            .inspect_provider_history("prod", "acme", id, &original)
            .await,
        Err(ManagementError::Forbidden)
    ));
    assert_eq!(
        before,
        serde_json::to_value(coordinator.snapshot().await.unwrap()).unwrap()
    );
    tables.authority_revision = Some(3);
    tables.api_keys[0].role = "viewer".into();
    provider.reload(&tables).await.unwrap();
    assert!(matches!(
        allowed
            .inspect_provider_history("prod", "acme", id, &read_proof)
            .await,
        Err(ManagementError::Forbidden)
    ));
    assert!(
        !AuthorityCoordinator::connect(state, "prod", "acme")
            .await
            .unwrap()
            .snapshot()
            .await
            .unwrap()
            .changes
            .contains_key("stale-request")
    );
}

// Keep the ordered deployment/retirement contract together for review.
#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn retained_history_remains_authenticated_after_every_live_provider_is_removed() {
    use acteon_core::{Action, ProviderHistoryStatus};
    use acteon_executor::governed::GovernedProviderExecutor;
    use acteon_governance::context::{
        ContextSigningKey, ExecutionContextHandle, TrustedContextStore,
    };
    use acteon_governance::permit::PermitReference;
    use acteon_state::testing::faults::{FaultStore, FaultTiming, WriteOperation};
    let faults = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
    let state: Arc<dyn StateStore> = faults.clone();
    let (registry, actual) = registry_and_provider();
    let mut live_config = config();
    live_config.scopes[0].managers[0].can_read_history = true;
    let operator = live_config.scopes[0].managers[0].principal.clone();
    live_config.scopes[0].permits = vec![
        serde_json::from_value(json!({
            "id":"operator-incident", "revision":1, "subject":operator,
            "routes":[{"provider":"incident","action_type":"execute"}], "valid_from_ms":0,
            "limits":{"max_units":5,"max_concurrent":1,"deadline_ms":4_102_444_800_000_i64}
        }))
        .unwrap(),
    ];
    let prepared = registry
        .prepare(&live_config, ("auth-control", "deployment"), &[8; 32])
        .unwrap();
    let live = runtime(&registry, &live_config, state.clone()).await;
    let authority = authority(state.clone()).await;
    let mut tables = auth();
    tables.api_keys[0].grants[0].providers = vec!["incident".into()];
    tables.api_keys[0].grants[0].actions = vec!["execute".into()];
    let provider = Arc::new(
        AuthProvider::new_with_scope_projection(
            &tables,
            state.clone(),
            authority.clone(),
            live.projectors(),
        )
        .await
        .unwrap(),
    );
    live.publish_deployment_permits(None).await.unwrap();
    let live_proof = proof(provider).await;
    let binding = live_proof.scope("prod", "acme").unwrap();
    let coordinator = AuthorityCoordinator::connect(state.clone(), "prod", "acme")
        .await
        .unwrap();
    let contexts = Arc::new(
        TrustedContextStore::new(
            state.clone(),
            coordinator.clone(),
            "acteon.server.execution.v1".into(),
            "deployment-v1".into(),
            vec![ContextSigningKey::new("deployment-v1".into(), vec![9; 32]).unwrap()],
        )
        .unwrap(),
    );
    let clock = acteon_time::SystemClock::default();
    let action = Action::new(
        "prod",
        "acme",
        "incident",
        "execute",
        json!({"incident":42}),
    );
    let execution_id = uuid::Uuid::new_v4();
    let permits = vec![PermitReference {
        id: "operator-incident".into(),
        accepted_revision: 1,
    }];
    let context = prepared[0]
        .capture_root(
            acteon_server::execution_authority::RootExecutionRequest {
                admission_key: "retired-history",
                handle: ExecutionContextHandle::new(),
                execution_id,
                action: &action,
                selected: &actual,
                authentication: &binding,
                permits: &permits,
            },
            &coordinator,
            &contexts,
            &clock,
        )
        .await
        .unwrap();
    let reference = context.reference().unwrap();
    let driver = GovernedProviderExecutor::new(
        state.clone(),
        coordinator.clone(),
        contexts,
        prepared[0]
            .catalog()
            .resolve(&action, &actual)
            .unwrap()
            .clone(),
        acteon_executor::ExecutorConfig::default(),
        Arc::new(clock),
        None,
    )
    .unwrap()
    .require_credential_authority();
    // Persist the authentic operation but refuse admission before any HTTP send.
    faults
        .fail_next(
            acteon_state::KeyKind::Custom(acteon_governance::COORDINATOR_KIND.into()),
            WriteOperation::CompareAndSwap,
            FaultTiming::Before,
        )
        .unwrap();
    assert!(
        driver
            .execute(&reference, &permits, &action, &operator)
            .await
            .is_err()
    );
    assert_eq!(faults.consumed(), 1);
    assert!(matches!(
        live.inspect_provider_history("prod", "acme", execution_id, &live_proof)
            .await,
        Err(ManagementError::NotFound)
    )); // operator's work is outside this reader's allowlist
    let effects = prepared[0]
        .catalog()
        .definitions("prod", "acme")
        .into_iter()
        .map(|d| d.effect)
        .collect();
    drop(live);
    drop(prepared);
    drop(registry);

    let mut archived_config = live_config;
    let declaration = &mut archived_config.scopes[0];
    declaration.bootstrap = false;
    declaration.history_only = true;
    declaration.routes.clear();
    declaration.permits.clear();
    declaration.historical_effects = effects;
    let manager = &mut declaration.managers[0];
    manager.subjects = vec![operator.clone()];
    manager.routes.clear();
    manager.can_issue_permits = false;
    manager.can_intervene = false;
    let empty_registry = ExecutionProviderRegistry::default();
    let archived = Arc::new(runtime(&empty_registry, &archived_config, state.clone()).await);
    tables.authority_revision = Some(2);
    let provider = Arc::new(
        AuthProvider::new_with_scope_projection(
            &tables,
            state.clone(),
            authority,
            archived.projectors(),
        )
        .await
        .unwrap(),
    );
    let current_proof = proof(provider.clone()).await;
    let snapshot = coordinator.snapshot().await.unwrap();
    let credential = &snapshot.credentials["credential/operator"].authority;
    assert!(!credential.execution_enabled);
    assert_eq!(credential.ceiling.effects, Vec::new());
    let before = serde_json::to_value(snapshot).unwrap();
    assert!(matches!(
        archived
            .inspect_provider_history("prod", "acme", execution_id, &live_proof)
            .await,
        Err(ManagementError::Forbidden)
    ));
    let history = archived
        .inspect_provider_history("prod", "acme", execution_id, &current_proof)
        .await
        .unwrap();
    assert_eq!(history.subject, operator);
    assert_eq!(history.receipt.execution_id, execution_id.to_string());
    assert!(matches!(
        history.receipt.status,
        ProviderHistoryStatus::Prepared
    ));
    assert_eq!(history.receipt.attempts, 0);
    assert_eq!(
        coordinator.snapshot().await.unwrap().roots[&execution_id.to_string()].spent_units,
        0
    );
    let app = history_router(state.clone(), archived.clone(), provider);
    let response = app
        .oneshot(
            Request::builder()
                .uri(format!("/v1/governance/executions/{execution_id}"))
                .header("authorization", "Bearer operator-secret")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let wire: acteon_core::ProviderExecutionHistory = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(wire.subject, operator);
    assert_eq!(wire.receipt.execution_id, execution_id.to_string());
    assert!(matches!(
        wire.receipt.status,
        ProviderHistoryStatus::Prepared
    ));
    // A worker retaining the old adapter must also observe current credential disablement.
    assert!(matches!(
        driver
            .execute(&reference, &permits, &action, &operator)
            .await,
        Err(acteon_executor::governed::GovernedProviderError::Admission(
            _
        ))
    ));
    let retained_authority =
        acteon_executor::ProviderExecutionAuthority::new_trusted(reference, operator, permits);
    let outcome = archived
        .mediator()
        .execute(acteon_executor::ProviderInvocation {
            action: &action,
            selected: &actual,
            context: None,
            origin: acteon_executor::ProviderInvocationOrigin::Dispatch,
            authority: Some(&retained_authority),
        })
        .await;
    assert!(
        matches!(outcome, acteon_core::ActionOutcome::Failed(error) if error.code == "PROVIDER_UNQUALIFIED")
    );
    assert_eq!(
        before,
        serde_json::to_value(coordinator.snapshot().await.unwrap()).unwrap()
    );
}

#[test]
fn history_only_declarations_reject_every_live_or_write_grant() {
    let archive = history_archive_config();
    archive.validate(("auth-control", "deployment")).unwrap();
    ExecutionProviderRegistry::default()
        .prepare(&archive, ("auth-control", "deployment"), &[8; 32])
        .unwrap();
    let baseline = serde_json::to_value(&archive).unwrap();
    for (pointer, replacement) in [
        ("/scopes/0/history_only", json!(false)),
        ("/scopes/0/bootstrap", json!(true)),
        (
            "/scopes/0/routes",
            json!([{"provider":"incident","action_type":"execute"}]),
        ),
        (
            "/scopes/0/chains",
            json!([{"name":"hidden-chain","subjects":[{"id":"agent/maya","kind":"agent"}]}]),
        ),
        ("/scopes/0/historical_effects", json!([])),
        ("/scopes/0/managers", json!([])),
        ("/scopes/0/managers/0/can_read_history", json!(false)),
        ("/scopes/0/managers/0/can_issue_permits", json!(true)),
        ("/scopes/0/managers/0/can_intervene", json!(true)),
    ] {
        let mut wire = baseline.clone();
        let (parent, key) = pointer.rsplit_once('/').unwrap();
        wire.pointer_mut(parent)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert(key.into(), replacement);
        let changed: ExecutionAuthorityConfig = serde_json::from_value(wire).unwrap();
        assert!(
            changed.validate(("auth-control", "deployment")).is_err(),
            "accepted {pointer}"
        );
    }
    let mut workforce = archive.clone();
    workforce.scopes[0].managers[0].workforce = Some(
        serde_json::from_value(json!({
            "teams":[], "job_classes":[], "can_manage_roster":true
        }))
        .unwrap(),
    );
    assert!(workforce.validate(("auth-control", "deployment")).is_err());
}

#[tokio::test]
async fn history_only_requires_existing_state_and_does_not_bootstrap_a_new_scope() {
    let registry = ExecutionProviderRegistry::default();
    let prepared = registry
        .prepare(
            &history_archive_config(),
            ("auth-control", "deployment"),
            &[8; 32],
        )
        .unwrap();
    let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let result = ExecutionAuthorityRuntime::install(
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
            signing_key: vec![9; 32].into(),
        },
    )
    .await;
    assert!(
        matches!(result, Err(error) if error == "execution scope unavailable or requires reviewed cutover")
    );
    assert_eq!(
        state
            .scan_keys_by_kind(acteon_state::KeyKind::Custom(
                acteon_governance::COORDINATOR_KIND.into()
            ))
            .await
            .unwrap(),
        Vec::new()
    );
}

#[tokio::test]
async fn history_http_revalidates_authority_after_a_paused_receipt_read() {
    use acteon_state::testing::faults::{FaultTiming, ReadOperation};
    for race in [
        HistoryReadRace::Unchanged,
        HistoryReadRace::RoleOffboarding,
        HistoryReadRace::CredentialRevocation,
        HistoryReadRace::SubjectRevocation,
        HistoryReadRace::AuthenticationSourceDisable,
        HistoryReadRace::AuthenticationEpochRotation,
        HistoryReadRace::AuthenticationSourceUnavailable,
        HistoryReadRace::UnavailableSourceWithExpiry,
        HistoryReadRace::ManagementExpiry,
        HistoryReadRace::CorruptionWithExpiry,
        HistoryReadRace::ResourceClosure,
    ] {
        let mut fixture = history_read_fixture().await;
        let router = history_router(
            fixture.state.clone(),
            fixture.runtime.clone(),
            fixture.provider.clone(),
        );
        let (reached, resume) = fixture
            .faults
            .pause_next_read(
                acteon_state::KeyKind::Custom(acteon_executor::governed::OPERATION_KIND.into()),
                ReadOperation::Get,
                FaultTiming::After,
            )
            .unwrap();
        let request = Request::builder()
            .uri(format!(
                "/v1/governance/executions/{}",
                fixture.execution_id
            ))
            .header("authorization", "Bearer operator-secret")
            .body(Body::empty())
            .unwrap();
        let reading = tokio::spawn(router.clone().oneshot(request));
        tokio::time::timeout(std::time::Duration::from_secs(5), reached)
            .await
            .unwrap()
            .unwrap();
        fixture.change_during_read(race).await;
        let coordinator = AuthorityCoordinator::connect(fixture.state.clone(), "prod", "acme")
            .await
            .unwrap();
        let before_resume = serde_json::to_value(coordinator.snapshot().await.unwrap()).unwrap();
        let source_key = acteon_state::StateKey::new(
            "auth-control",
            "deployment",
            acteon_state::KeyKind::Custom(acteon_governance::COORDINATOR_KIND.into()),
            "authority",
        );
        let source_before_resume = fixture.state.get(&source_key).await.unwrap();
        resume.send(()).unwrap();
        let response = tokio::time::timeout(std::time::Duration::from_secs(5), reading)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        fixture.assert_read_response(race, status, &value).await;
        assert_eq!(fixture.faults.consumed(), 2);
        assert_eq!(
            before_resume,
            serde_json::to_value(coordinator.snapshot().await.unwrap()).unwrap(),
            "{race:?}: read changed authority or accounting"
        );
        assert_eq!(
            source_before_resume,
            fixture.state.get(&source_key).await.unwrap(),
            "{race:?}: read changed authentication authority"
        );
        if matches!(race, HistoryReadRace::ResourceClosure) {
            let fresh = fixture
                .runtime
                .inspect_provider_history("prod", "acme", fixture.execution_id, &fixture.proof)
                .await
                .unwrap();
            assert_eq!(fresh.subject.id(), "operator");
        }
    }
}

#[test]
fn reconciliation_configuration_requires_an_independent_exact_resource_ceiling() {
    use acteon_core::{ResourceKind, ResourceRef};
    let mut configuration = config();
    assert!(!configuration.scopes[0].managers[0].can_reconcile);
    configuration.scopes[0].managers[0].can_reconcile = true;
    assert!(
        configuration
            .validate(("auth-control", "deployment"))
            .is_err()
    );
    let resource = ResourceRef::new(ResourceKind::Endpoint, "prod", "acme", "incident").unwrap();
    configuration.scopes[0].managers[0].reconciliation_resources = vec![resource.clone()];
    configuration
        .validate(("auth-control", "deployment"))
        .unwrap();
    configuration.scopes[0].managers[0]
        .reconciliation_resources
        .push(resource);
    assert!(
        configuration
            .validate(("auth-control", "deployment"))
            .is_err()
    );
    configuration.scopes[0].managers[0].reconciliation_resources =
        vec![ResourceRef::new(ResourceKind::Endpoint, "prod", "foreign", "incident").unwrap()];
    assert!(
        configuration
            .validate(("auth-control", "deployment"))
            .is_err()
    );
    configuration.scopes[0].managers[0].can_reconcile = false;
    assert!(
        configuration
            .validate(("auth-control", "deployment"))
            .is_err()
    );
}
#[tokio::test]
async fn trusted_reconciliation_installation_is_exact_bounded_and_does_not_mutate_state() {
    use acteon_server::execution_authority::TrustedReconciliationInstallation;
    for case in 0..5 {
        let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
        let runtime = runtime(&registry(), &config(), state.clone()).await;
        let coordinator = AuthorityCoordinator::connect(state, "prod", "acme")
            .await
            .unwrap();
        let original = serde_json::to_value(coordinator.snapshot().await.unwrap()).unwrap();
        let installation = || TrustedReconciliationInstallation {
            namespace: if case == 1 { "foreign" } else { "prod" }.into(),
            tenant: "acme".into(),
            bindings: std::collections::BTreeMap::from([(
                if case == 2 {
                    "bad-digest".into()
                } else {
                    "a".repeat(64)
                },
                installed_finality_verifier(),
            )]),
        };
        let installations = match case {
            3 => vec![installation(), installation()],
            4 => vec![],
            _ => vec![installation()],
        };
        let result = runtime.with_trusted_reconciliation_verifiers(installations);
        if case == 0 {
            let runtime = result.unwrap();
            assert!(runtime.reconciliation_store("prod", "acme").is_some());
            assert!(runtime.reconciliation_store("prod", "foreign").is_none());
            assert!(
                runtime
                    .with_trusted_reconciliation_verifiers(vec![installation()])
                    .is_err()
            );
        } else {
            assert!(result.is_err());
        }
        assert_eq!(
            serde_json::to_value(coordinator.snapshot().await.unwrap()).unwrap(),
            original
        );
    }
}

#[tokio::test]
async fn reconciliation_management_requires_its_own_grant_and_host_installation() {
    use acteon_executor::governed::OPERATION_KIND;
    for enabled in [false, true] {
        let f = history_read_fixture_with_reconciliation(enabled).await;
        let key = acteon_state::StateKey::new(
            "prod",
            "acme",
            acteon_state::KeyKind::Custom(OPERATION_KIND.into()),
            f.execution_id.to_string(),
        );
        let raw = f.state.get(&key).await.unwrap().unwrap();
        let op: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let context: acteon_core::ExecutionContextReference =
            serde_json::from_value(op["context"].clone()).unwrap();
        let result = f
            .runtime
            .provider_reconciliation_attempt(&context, 0, &f.proof)
            .await;
        assert!(matches!(
            (enabled, result),
            (false, Err(ManagementError::Forbidden)) | (true, Err(ManagementError::Unavailable))
        ));
        let result = f
            .runtime
            .reconcile_provider_attempt(&context, 0, b"untrusted", &f.proof)
            .await;
        assert!(matches!(
            (enabled, result),
            (false, Err(ManagementError::Forbidden)) | (true, Err(ManagementError::Unavailable))
        ));
        let coordinator = AuthorityCoordinator::connect(f.state.clone(), "prod", "acme")
            .await
            .unwrap();
        assert!(coordinator.snapshot().await.unwrap().starts.is_empty());
    }
}
#[tokio::test]
async fn reconciliation_http_correlates_accepts_and_replays_without_a_provider_invocation() {
    let f = history_read_fixture_with_verifier(true, true).await;
    register_abandoned_reconciliation_attempt(&f).await;
    let app = history_router(f.state.clone(), f.runtime.clone(), f.provider.clone());
    let response = reconciliation_http(app.clone(), f.execution_id, None).await;
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "no-store");
    let correlation: acteon_core::ProviderReconciliationCorrelation =
        serde_json::from_value(response_json(response).await).unwrap();
    assert_eq!(correlation.context.execution_id(), f.execution_id);
    let descriptor = serde_json::from_value(serde_json::to_value(correlation).unwrap()).unwrap();
    let proof = acteon_executor::governed::reconciliation::sign_finality_receipt(
        descriptor,
        acteon_executor::governed::reconciliation::ProviderFinality::NoEffect {
            reason: "source sealed an abandoned attempt before any send".into(),
        },
        "qualified-source-v1",
        "dedicated-key",
        &[47; 32],
    )
    .unwrap();
    let accepted = reconciliation_http(app.clone(), f.execution_id, Some(&proof)).await;
    assert_eq!(accepted.status(), axum::http::StatusCode::OK);
    let receipt: acteon_core::ProviderHistoryReceipt =
        serde_json::from_value(response_json(accepted).await).unwrap();
    assert!(matches!(
        receipt.status,
        acteon_core::ProviderHistoryStatus::Completed { .. }
    ));
    let coordinator = AuthorityCoordinator::connect(f.state.clone(), "prod", "acme")
        .await
        .unwrap();
    let original = coordinator.snapshot().await.unwrap();
    let start = original.starts.values().next().unwrap();
    assert!(start.evidence.is_none());
    assert_eq!(
        start
            .reconciliation_acceptance
            .as_ref()
            .unwrap()
            .operator
            .id(),
        "operator"
    );
    assert_eq!(original.roots[&f.execution_id.to_string()].spent_units, 1);
    assert_eq!(
        original.roots[&f.execution_id.to_string()].active_attempts,
        0
    );
    let replay = reconciliation_http(app.clone(), f.execution_id, Some(&proof)).await;
    assert_eq!(replay.status(), axum::http::StatusCode::OK);
    assert_eq!(
        serde_json::to_value(coordinator.snapshot().await.unwrap()).unwrap(),
        serde_json::to_value(original).unwrap()
    );
    let history = f
        .runtime
        .inspect_provider_history("prod", "acme", f.execution_id, &f.proof)
        .await
        .unwrap();
    assert!(
        history.attempts[0]
            .reconciliation
            .as_ref()
            .unwrap()
            .acceptance
            .is_some()
    );
    assert_eq!(
        reconciliation_http(app, f.execution_id, None)
            .await
            .status(),
        axum::http::StatusCode::CONFLICT
    );
    assert_eq!(
        f.state
            .scan_keys_by_kind(acteon_state::KeyKind::Custom(
                acteon_executor::governed::RESULT_KIND.into()
            ))
            .await
            .unwrap(),
        Vec::new()
    );
}
