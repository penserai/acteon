use super::*;

#[tokio::test]
async fn reconciliation_http_preserves_permission_qualification_and_ownership_refusals() {
    for (granted, qualified, expected) in
        [(false, true, 403), (true, false, 503), (true, true, 404)]
    {
        let f = history_read_fixture_with_verifier(granted, qualified).await;
        let app = history_router(f.state.clone(), f.runtime.clone(), f.provider.clone());
        for proof in [None, Some(b"untrusted".as_slice())] {
            let response = reconciliation_http(app.clone(), uuid::Uuid::new_v4(), proof).await;
            assert_eq!(response.status().as_u16(), expected);
        }
        let unauthenticated = app
            .oneshot(
                Request::builder()
                    .uri(reconciliation_url(f.execution_id, "correlation"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            unauthenticated.status(),
            axum::http::StatusCode::UNAUTHORIZED
        );
    }
}

#[tokio::test]
async fn reconciliation_http_rejects_untrusted_oversized_and_unknown_field_proofs_without_settlement()
 {
    let f = history_read_fixture_with_verifier(true, true).await;
    register_abandoned_reconciliation_attempt(&f).await;
    let app = history_router(f.state.clone(), f.runtime.clone(), f.provider.clone());
    let coordinator = AuthorityCoordinator::connect(f.state.clone(), "prod", "acme")
        .await
        .unwrap();
    let before = serde_json::to_value(coordinator.snapshot().await.unwrap()).unwrap();
    for body in [
        json!({"proof_base64":"%%%"}),
        json!({"proof_base64":"A".repeat(87_385)}),
        json!({"proof_base64":"e30=","verifier":"request-chosen"}),
        json!({"proof_base64":"e30="}),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(reconciliation_url(f.execution_id, "reconciliation"))
                    .header("authorization", "Bearer operator-secret")
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&http_input(&body)).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(response.status().is_client_error());
        assert_eq!(
            serde_json::to_value(coordinator.snapshot().await.unwrap()).unwrap(),
            before
        );
    }
    assert_eq!(
        f.state
            .scan_keys_by_kind(acteon_state::KeyKind::Custom(
                acteon_executor::governed::reconciliation::RECONCILIATION_KIND.into()
            ))
            .await
            .unwrap(),
        Vec::new()
    );
}
#[tokio::test]
async fn reconciliation_http_source_offboarding_during_lookup_refuses_both_routes_without_writes() {
    use acteon_state::testing::faults::{FaultTiming, ReadOperation};
    for accepting in [false, true] {
        let mut f = history_read_fixture_with_verifier(true, true).await;
        register_abandoned_reconciliation_attempt(&f).await;
        let app = history_router(f.state.clone(), f.runtime.clone(), f.provider.clone());
        let coordinator = AuthorityCoordinator::connect(f.state.clone(), "prod", "acme")
            .await
            .unwrap();
        let before = serde_json::to_value(coordinator.snapshot().await.unwrap()).unwrap();
        let (reached, resume) = f
            .faults
            .pause_next_read(
                acteon_state::KeyKind::Custom(acteon_executor::governed::OPERATION_KIND.into()),
                ReadOperation::Get,
                FaultTiming::After,
            )
            .unwrap();
        let execution_id = f.execution_id;
        let pending = tokio::spawn(async move {
            reconciliation_http(
                app,
                execution_id,
                accepting.then_some(b"untrusted".as_slice()),
            )
            .await
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), reached)
            .await
            .unwrap()
            .unwrap();
        f.change_during_read(HistoryReadRace::AuthenticationSourceDisable)
            .await;
        resume.send(()).unwrap();
        let response = tokio::time::timeout(std::time::Duration::from_secs(5), pending)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::FORBIDDEN);
        let value = response_json(response).await;
        assert!(value.get("context").is_none());
        assert!(value.get("token").is_none());
        assert_eq!(
            serde_json::to_value(coordinator.snapshot().await.unwrap()).unwrap(),
            before
        );
        assert_eq!(
            f.state
                .scan_keys_by_kind(acteon_state::KeyKind::Custom(
                    acteon_executor::governed::reconciliation::RECONCILIATION_KIND.into()
                ))
                .await
                .unwrap(),
            Vec::new()
        );
    }
}

#[test]
fn reconciliation_only_rejects_bootstrap_live_work_and_unrelated_write_grants() {
    let registry = ExecutionProviderRegistry::default();
    let archive = reconciliation_archive_config();
    assert!(
        registry
            .prepare(&archive, ("auth-control", "deployment"), &[8; 32])
            .is_ok()
    );
    for (pointer, value) in [
        ("/scopes/0/bootstrap", json!(true)),
        ("/scopes/0/history_only", json!(true)),
        ("/scopes/0/reconciliation_only", json!(false)),
        ("/scopes/0/historical_effects", json!([])),
        (
            "/scopes/0/routes",
            json!([{"provider":"incident","action_type":"execute"}]),
        ),
        (
            "/scopes/0/chains",
            json!([{"name":"incident","subjects":[{"id":"agent/maya","kind":"agent"}]}]),
        ),
        (
            "/scopes/0/permits",
            json!([{"id":"new", "revision":1,"subject":{"id":"agent/maya","kind":"agent"},
            "routes":[],"valid_from_ms":0,"limits":{"max_units":1,"max_concurrent":1,"deadline_ms":4_102_444_800_000_i64}}]),
        ),
        ("/scopes/0/managers/0/can_issue_permits", json!(true)),
        ("/scopes/0/managers/0/can_intervene", json!(true)),
        (
            "/scopes/0/managers/0/workforce",
            json!({"teams":[],"job_classes":[],"can_manage_roster":true}),
        ),
    ] {
        let mut value_config = serde_json::to_value(&archive).unwrap();
        let (parent, field) = pointer.rsplit_once('/').unwrap();
        value_config
            .pointer_mut(parent)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert(field.into(), value);
        let candidate: Result<ExecutionAuthorityConfig, _> = serde_json::from_value(value_config);
        assert!(
            candidate.is_err()
                || registry
                    .prepare(
                        &candidate.unwrap(),
                        ("auth-control", "deployment"),
                        &[8; 32]
                    )
                    .is_err(),
            "{pointer}"
        );
    }
}

#[tokio::test]
async fn reconciliation_only_settles_retained_attempts_without_live_provider_authority() {
    let mut f = history_read_fixture_with_verifier(true, true).await;
    register_abandoned_reconciliation_attempt(&f).await;
    let correlation = f
        .runtime
        .provider_reconciliation_context("prod", "acme", f.execution_id, &f.proof)
        .await
        .unwrap();
    let attempt = f
        .runtime
        .provider_reconciliation_attempt(&correlation, 0, &f.proof)
        .await
        .unwrap();
    let signed = acteon_executor::governed::reconciliation::sign_finality_receipt(
        attempt.clone(),
        acteon_executor::governed::reconciliation::ProviderFinality::NoEffect {
            reason: "external source irrevocably fenced the retained attempt".into(),
        },
        "qualified-source-v1",
        "dedicated-key",
        &[47; 32],
    )
    .unwrap();
    let old_proof = f.proof.clone();
    deploy_reconciliation_archive(&mut f, attempt.binding_digest, true).await;
    let coordinator = AuthorityCoordinator::connect(f.state.clone(), "prod", "acme")
        .await
        .unwrap();
    let snapshot = coordinator.snapshot().await.unwrap();
    assert_eq!(
        snapshot.roots[&f.execution_id.to_string()].active_attempts,
        1
    );
    assert!(matches!(
        f.runtime
            .inspect_provider_history("prod", "acme", f.execution_id, &old_proof)
            .await,
        Err(ManagementError::Forbidden)
    ));
    assert!(matches!(
        f.runtime
            .reconcile_provider_attempt(&correlation, 0, &signed, &old_proof)
            .await,
        Err(ManagementError::Forbidden)
    ));
    let app = history_router(f.state.clone(), f.runtime.clone(), f.provider.clone());
    assert_eq!(
        reconciliation_http(app.clone(), f.execution_id, None)
            .await
            .status(),
        200
    );
    let response = reconciliation_http(app.clone(), f.execution_id, Some(&signed)).await;
    assert_eq!(response.status(), 200);
    let receipt: acteon_core::ProviderHistoryReceipt =
        serde_json::from_value(response_json(response).await).unwrap();
    assert!(matches!(
        receipt.status,
        acteon_core::ProviderHistoryStatus::Completed {
            outcome: acteon_core::ActionOutcome::Failed(_)
        }
    ));
    let settled = serde_json::to_value(coordinator.snapshot().await.unwrap()).unwrap();
    assert_eq!(
        reconciliation_http(app, f.execution_id, Some(&signed))
            .await
            .status(),
        200
    );
    assert_eq!(
        serde_json::to_value(coordinator.snapshot().await.unwrap()).unwrap(),
        settled
    );
    assert_eq!(
        settled["roots"][f.execution_id.to_string()]["active_attempts"],
        0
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
        f.state
            .scan_keys_by_kind(acteon_state::KeyKind::Custom(
                acteon_executor::governed::RESULT_KIND.into()
            ))
            .await
            .unwrap(),
        Vec::new()
    );
    assert_archive_denies_live_management(&f).await;
}

#[tokio::test]
async fn reconciliation_only_requires_existing_state_without_bootstrap() {
    let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let registry = ExecutionProviderRegistry::default();
    let prepared = registry
        .prepare(
            &reconciliation_archive_config(),
            ("auth-control", "deployment"),
            &[8; 32],
        )
        .unwrap();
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
    assert!(result.is_err());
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
async fn reconciliation_only_does_not_require_or_imply_history_access() {
    let mut f = history_read_fixture_with_verifier(true, true).await;
    register_abandoned_reconciliation_attempt(&f).await;
    let context = f
        .runtime
        .provider_reconciliation_context("prod", "acme", f.execution_id, &f.proof)
        .await
        .unwrap();
    let attempt = f
        .runtime
        .provider_reconciliation_attempt(&context, 0, &f.proof)
        .await
        .unwrap();
    let signed = acteon_executor::governed::reconciliation::sign_finality_receipt(
        attempt.clone(),
        acteon_executor::governed::reconciliation::ProviderFinality::NoEffect {
            reason: "external source irrevocably fenced the retained attempt".into(),
        },
        "qualified-source-v1",
        "dedicated-key",
        &[47; 32],
    )
    .unwrap();
    deploy_reconciliation_archive(&mut f, attempt.binding_digest, false).await;
    assert!(matches!(
        f.runtime
            .inspect_provider_history("prod", "acme", f.execution_id, &f.proof)
            .await,
        Err(ManagementError::Forbidden)
    ));
    let app = history_router(f.state.clone(), f.runtime.clone(), f.provider.clone());
    assert_eq!(
        reconciliation_http(app.clone(), f.execution_id, None)
            .await
            .status(),
        200
    );
    assert_eq!(
        reconciliation_http(app, f.execution_id, Some(&signed))
            .await
            .status(),
        200
    );
    assert!(matches!(
        f.runtime
            .inspect_provider_history("prod", "acme", f.execution_id, &f.proof)
            .await,
        Err(ManagementError::Forbidden)
    ));
    assert_archive_denies_live_management(&f).await;
}

#[tokio::test]
async fn registry_http_requires_independent_exact_agent_bounds() {
    for agents in [vec![], vec!["other".into()]] {
        let f = registry_http_fixture(agents).await;
        let coordinator = AuthorityCoordinator::connect(f.state.clone(), "prod", "acme")
            .await
            .unwrap();
        let before = serde_json::to_value(coordinator.snapshot().await.unwrap()).unwrap();
        let (status, _) = registry_http(
            &f.app,
            "POST",
            "/v1/governance/registry",
            Some(&registry_request("denied")),
        )
        .await;
        assert_eq!(status, 403);
        let (status, _) = registry_http(
            &f.app,
            "GET",
            "/v1/governance/registry/maya?projection=agent",
            None,
        )
        .await;
        assert_eq!(status, 403);
        assert!(f.state.get(&registry_agent_key()).await.unwrap().is_none());
        assert_eq!(
            before,
            serde_json::to_value(coordinator.snapshot().await.unwrap()).unwrap()
        );
    }
}

#[tokio::test]
async fn registry_http_replay_preserves_known_receipt_and_projection_version() {
    let f = registry_http_fixture(vec!["maya".into()]).await;
    let mut request = registry_request("create-maya");
    request["value"]["admin_state"] = json!("banned");
    request["value"]["admin_set_by"] = json!("forged-admin");
    let (status, first) =
        registry_http(&f.app, "POST", "/v1/governance/registry", Some(&request)).await;
    assert_eq!(status, 200);
    assert_eq!(first["delivery_complete"], true);
    assert_eq!(first["applied"], true);
    assert_eq!(first["actor"], "operator");
    let retained = f
        .state
        .get_versioned(&registry_agent_key())
        .await
        .unwrap()
        .unwrap();
    let actual: acteon_core::Agent = serde_json::from_str(&retained.0).unwrap();
    assert_eq!(actual.admin_set_by.as_deref(), Some("operator"));
    let (status, replay) =
        registry_http(&f.app, "POST", "/v1/governance/registry", Some(&request)).await;
    assert_eq!(status, 200);
    assert_eq!(replay, first);
    assert_eq!(
        retained,
        f.state
            .get_versioned(&registry_agent_key())
            .await
            .unwrap()
            .unwrap()
    );
    request["value"]["display_name"] = json!("changed");
    assert_eq!(
        registry_http(&f.app, "POST", "/v1/governance/registry", Some(&request))
            .await
            .0,
        409
    );
    assert_eq!(
        retained,
        f.state
            .get_versioned(&registry_agent_key())
            .await
            .unwrap()
            .unwrap()
    );
}

#[tokio::test]
async fn registry_http_rejects_foreign_projection_before_staging() {
    let f = registry_http_fixture(vec!["maya".into()]).await;
    let coordinator = AuthorityCoordinator::connect(f.state.clone(), "prod", "acme")
        .await
        .unwrap();
    let before = serde_json::to_value(coordinator.snapshot().await.unwrap()).unwrap();
    for (field, value) in [
        ("namespace", "other"),
        ("tenant", "other"),
        ("agent_id", "other"),
    ] {
        let mut request = registry_request("foreign");
        request["value"][field] = json!(value);
        assert_eq!(
            registry_http(&f.app, "POST", "/v1/governance/registry", Some(&request))
                .await
                .0,
            400
        );
    }
    let mut oversized = registry_request("oversized");
    oversized["value"]["display_name"] = json!("x".repeat(256 * 1024));
    assert_eq!(
        registry_http(&f.app, "POST", "/v1/governance/registry", Some(&oversized))
            .await
            .0,
        400
    );
    assert_eq!(
        before,
        serde_json::to_value(coordinator.snapshot().await.unwrap()).unwrap()
    );
    assert!(f.state.get(&registry_agent_key()).await.unwrap().is_none());
}

#[tokio::test]
async fn registry_http_lost_projection_acknowledgement_never_resends() {
    use acteon_state::testing::faults::{FaultTiming, WriteOperation};
    for timing in [FaultTiming::Before, FaultTiming::After] {
        let f = registry_http_fixture(vec!["maya".into()]).await;
        let request = registry_request("uncertain-create");
        f.state
            .fail_next(
                acteon_state::KeyKind::BusAgent,
                WriteOperation::CheckAndSet,
                timing,
            )
            .unwrap();
        assert_eq!(
            registry_http(&f.app, "POST", "/v1/governance/registry", Some(&request))
                .await
                .0,
            503
        );
        let retained = f.state.get_versioned(&registry_agent_key()).await.unwrap();
        assert_eq!(retained.is_some(), matches!(timing, FaultTiming::After));
        for _ in 0..2 {
            let (status, response) =
                registry_http(&f.app, "POST", "/v1/governance/registry", Some(&request)).await;
            assert_eq!(status, 503);
            assert_eq!(response["code"], "governance_unavailable");
            assert_eq!(
                retained,
                f.state.get_versioned(&registry_agent_key()).await.unwrap()
            );
        }
        let snapshot = AuthorityCoordinator::connect(f.state.clone(), "prod", "acme")
            .await
            .unwrap()
            .snapshot()
            .await
            .unwrap();
        assert!(snapshot.changes["uncertain-create"].pending);
        assert_eq!(snapshot.starts.len(), 1);
    }
}

#[tokio::test]
async fn registry_http_legacy_card_writes_cannot_bypass_governed_scope() {
    let f = registry_http_fixture(vec!["maya".into()]).await;
    let card = json!(acteon_core::AgentCard::new(
        "maya", "prod", "acme", "Maya", "1"
    ));
    for (method, body) in [("PUT", Some(&card)), ("DELETE", None)] {
        let (status, response) =
            registry_http(&f.app, method, "/v1/bus/agents/maya/card", body).await;
        assert_eq!(status, 409);
        assert_eq!(response["code"], "governed_registry_mutation_required");
    }
    let key =
        acteon_state::StateKey::new("prod", "acme", acteon_state::KeyKind::BusAgentCard, "maya");
    assert!(f.state.get(&key).await.unwrap().is_none());
}

#[tokio::test]
async fn registry_http_mutation_retires_qualification_even_on_known_version_conflict() {
    use acteon_core::{PrincipalIdentity, PrincipalKind, ResourceKind, ResourceRef};
    use acteon_governance::registry::{AgentRegistryIssuanceCeiling, AgentRegistryQualification};
    for conflict in [false, true] {
        let f = registry_http_fixture(vec!["maya".into()]).await;
        let coordinator = AuthorityCoordinator::connect(f.state.clone(), "prod", "acme")
            .await
            .unwrap();
        let qualification = AgentRegistryQualification {
            agent: ResourceRef::new(ResourceKind::Agent, "prod", "acme", "maya").unwrap(),
            target: PrincipalIdentity::new("agent/maya", PrincipalKind::Agent).unwrap(),
            revision: 1,
            bindings: std::collections::BTreeMap::from([("work".into(), "a".repeat(64))]),
        };
        let ceiling = AgentRegistryIssuanceCeiling {
            issuer: PrincipalIdentity::new("operator", PrincipalKind::Human).unwrap(),
            approved: vec![qualification.clone()],
            valid_from_ms: 0,
            deadline_ms: 4_102_444_800_000_i64,
        };
        coordinator
            .publish_agent_registry(
                "qualify-maya",
                qualification,
                0,
                &ceiling,
                &coordinator.snapshot().await.unwrap().stamp(),
                "reviewed qualification",
                &acteon_time::SystemClock::default(),
            )
            .await
            .unwrap();
        if conflict {
            f.state
                .set(
                    &registry_agent_key(),
                    &serde_json::to_string(&acteon_core::Agent::new("maya", "prod", "acme"))
                        .unwrap(),
                    None,
                )
                .await
                .unwrap();
        }
        let prior = f.state.get_versioned(&registry_agent_key()).await.unwrap();
        let mut request = registry_request("mutate-qualified-maya");
        request["expected_registry_revision"] = json!(1);
        let (status, _) =
            registry_http(&f.app, "POST", "/v1/governance/registry", Some(&request)).await;
        assert_eq!(status, if conflict { 409 } else { 200 });
        let snapshot = coordinator.snapshot().await.unwrap();
        assert!(snapshot.agent_registry["maya"].retired);
        assert!(!snapshot.changes["mutate-qualified-maya"].pending);
        assert_eq!(snapshot.starts.len(), 1);
        if conflict {
            assert_eq!(
                prior,
                f.state.get_versioned(&registry_agent_key()).await.unwrap()
            );
        }
        let (status, observed) = registry_http(
            &f.app,
            "GET",
            "/v1/governance/registry/maya?projection=agent",
            None,
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(observed["registry_revision"], 1);
        assert_eq!(observed["qualification_retired"], true);
        // Descriptive active metadata must never restore the old execution epoch.
        let raw = f.state.get(&registry_agent_key()).await.unwrap().unwrap();
        let row: acteon_core::Agent = serde_json::from_str(&raw).unwrap();
        assert_eq!(row.admin_state, acteon_core::AgentAdminState::Active);
    }
}

#[test]
fn registry_manager_agent_bounds_reject_unbounded_or_nonintervening_declarations() {
    let original = serde_json::to_value(config()).unwrap();
    for agents in [
        json!(["*"]),
        json!(["maya", "maya"]),
        json!([""]),
        json!(["maya\n"]),
    ] {
        let mut wire = original.clone();
        wire["scopes"][0]["managers"][0]["agents"] = agents;
        let configuration: ExecutionAuthorityConfig = serde_json::from_value(wire).unwrap();
        assert!(
            configuration
                .validate(("auth-control", "deployment"))
                .is_err()
        );
    }
    let mut configuration = config();
    configuration.scopes[0].managers[0].agents = vec!["maya".into()];
    configuration.scopes[0].managers[0].can_intervene = false;
    assert!(
        configuration
            .validate(("auth-control", "deployment"))
            .is_err()
    );
}

#[tokio::test]
async fn registry_http_legacy_guard_survives_uninstalled_runtime_and_unreadable_authority() {
    let f = registry_http_fixture(vec!["maya".into()]).await;
    let app = history_router_with_runtime(f.state.clone(), None, f.provider, false);
    let uri = "/v1/bus/agents/maya/card";
    let (status, response) = registry_http(&app, "DELETE", uri, None).await;
    assert_eq!(status, 409);
    assert_eq!(response["code"], "governed_registry_mutation_required");
    let authority_key = acteon_state::StateKey::new(
        "prod",
        "acme",
        acteon_state::KeyKind::Custom(acteon_governance::COORDINATOR_KIND.into()),
        "authority",
    );
    f.state
        .set(&authority_key, "not-readable-authority", None)
        .await
        .unwrap();
    let (status, response) = registry_http(&app, "DELETE", uri, None).await;
    assert_eq!(status, 503);
    assert_eq!(response["code"], "registry_authority_unavailable");
    let card_key =
        acteon_state::StateKey::new("prod", "acme", acteon_state::KeyKind::BusAgentCard, "maya");
    assert!(f.state.get(&card_key).await.unwrap().is_none());
}

#[cfg(feature = "bus")]
#[tokio::test]
async fn registry_http_all_legacy_bus_metadata_writers_refuse_governed_scope() {
    let f = registry_http_fixture(vec!["maya".into()]).await;
    let app = history_router_with_runtime(f.state.clone(), None, f.provider, true);
    let coordinator = AuthorityCoordinator::connect(f.state.clone(), "prod", "acme")
        .await
        .unwrap();
    let before = serde_json::to_value(coordinator.snapshot().await.unwrap()).unwrap();
    let register = json!({"namespace":"prod", "tenant":"acme", "agent_id":"maya"});
    let update = json!({"display_name":"unguarded replacement"});
    let admin = json!({"admin_state":"active"});
    for (method, uri, body) in [
        ("POST", "/v1/bus/agents", Some(&register)),
        ("PUT", "/v1/bus/agents/maya", Some(&update)),
        ("DELETE", "/v1/bus/agents/maya", None),
        ("PUT", "/v1/bus/agents/maya/admin-state", Some(&admin)),
    ] {
        let (status, response) = registry_http(&app, method, uri, body).await;
        assert_eq!(status, 409, "{method} {uri}: {response}");
        assert_eq!(response["code"], "governed_registry_mutation_required");
    }
    assert!(f.state.get(&registry_agent_key()).await.unwrap().is_none());
    assert_eq!(
        before,
        serde_json::to_value(coordinator.snapshot().await.unwrap()).unwrap()
    );
}

#[tokio::test]
async fn registry_http_discovery_byte_limit_accepts_exact_boundary_and_rejects_before_staging() {
    use acteon_executor::delegation::MAX_PEER_REGISTRY_RECORD_BYTES;
    for projection in ["agent", "card"] {
        for unicode in [false, true] {
            for size in [
                MAX_PEER_REGISTRY_RECORD_BYTES - 1,
                MAX_PEER_REGISTRY_RECORD_BYTES,
                MAX_PEER_REGISTRY_RECORD_BYTES + 1,
            ] {
                let f = registry_http_fixture(vec!["maya".into()]).await;
                let coordinator = AuthorityCoordinator::connect(f.state.clone(), "prod", "acme")
                    .await
                    .unwrap();
                let before = serde_json::to_value(coordinator.snapshot().await.unwrap()).unwrap();
                let request = sized_registry_request(projection, size, unicode);
                let key = acteon_state::StateKey::new(
                    "prod",
                    "acme",
                    if projection == "card" {
                        acteon_state::KeyKind::BusAgentCard
                    } else {
                        acteon_state::KeyKind::BusAgent
                    },
                    "maya",
                );
                let (status, _) =
                    registry_http(&f.app, "POST", "/v1/governance/registry", Some(&request)).await;
                if size > MAX_PEER_REGISTRY_RECORD_BYTES {
                    assert_eq!(status, 400, "{projection} {size} unicode={unicode}");
                    assert!(f.state.get(&key).await.unwrap().is_none());
                    assert_eq!(
                        before,
                        serde_json::to_value(coordinator.snapshot().await.unwrap()).unwrap()
                    );
                } else {
                    assert_eq!(status, 200, "{projection} {size} unicode={unicode}");
                    let (raw, version) = f.state.get_versioned(&key).await.unwrap().unwrap();
                    assert_eq!(raw.len(), size);
                    assert_eq!(version, 1);
                    assert!(
                        !coordinator.snapshot().await.unwrap().changes["sized-projection"].pending
                    );
                    if projection == "card" {
                        let card: acteon_core::AgentCard = serde_json::from_str(&raw).unwrap();
                        assert!(acteon_executor::delegation::card_digest(&card).is_ok());
                    }
                }
            }
        }
    }
}

#[tokio::test]
async fn registry_http_can_inspect_and_delete_older_records_above_discovery_limit() {
    use acteon_executor::delegation::MAX_PEER_REGISTRY_RECORD_BYTES;
    for projection in ["agent", "card"] {
        let f = registry_http_fixture(vec!["maya".into()]).await;
        let mut request =
            sized_registry_request(projection, MAX_PEER_REGISTRY_RECORD_BYTES + 1, false);
        let key = acteon_state::StateKey::new(
            "prod",
            "acme",
            if projection == "card" {
                acteon_state::KeyKind::BusAgentCard
            } else {
                acteon_state::KeyKind::BusAgent
            },
            "maya",
        );
        // Previously accepted metadata remains inspectable under exact manager bounds.
        f.state
            .set(
                &key,
                &serde_json::to_string(&request["value"]).unwrap(),
                None,
            )
            .await
            .unwrap();
        let (status, view) = registry_http(
            &f.app,
            "GET",
            &format!("/v1/governance/registry/maya?projection={projection}"),
            None,
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(view["version"], 1);
        assert_eq!(view["value"], request["value"]);
        request["expected_projection_version"] = json!(1);
        request["value"] = serde_json::Value::Null;
        let (status, original) =
            registry_http(&f.app, "POST", "/v1/governance/registry", Some(&request)).await;
        assert_eq!(status, 200);
        assert_eq!(original["delivery_complete"], true);
        assert!(f.state.get(&key).await.unwrap().is_none());
        let (status, replay) =
            registry_http(&f.app, "POST", "/v1/governance/registry", Some(&request)).await;
        assert_eq!(status, 200);
        assert_eq!(replay, original);
        assert!(f.state.get(&key).await.unwrap().is_none());
    }
}
