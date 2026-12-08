use super::*;

#[test]
fn federation_configuration_is_canonical_and_policy_bound() {
    let registry = registry();
    let (configuration, _) = federation_config(&registry);
    let prepared = registry
        .prepare(&configuration, ("auth-control", "deployment"), &[8; 32])
        .unwrap();
    let fingerprint = prepared[0].policy_fingerprint().to_owned();

    let mut reordered = configuration.clone();
    let shape = &mut reordered.scopes[0].federation.as_mut().unwrap().trusts[0].approved[0];
    shape.ingress_effect.resources.reverse();
    shape.effects.reverse();
    assert_eq!(
        registry
            .prepare(&reordered, ("auth-control", "deployment"), &[8; 32])
            .unwrap()[0]
            .policy_fingerprint(),
        fingerprint
    );

    let mut changed = configuration;
    changed.scopes[0].federation.as_mut().unwrap().trusts[0].minimum_issuer_epoch += 1;
    assert_ne!(
        registry
            .prepare(&changed, ("auth-control", "deployment"), &[8; 32])
            .unwrap()[0]
            .policy_fingerprint(),
        fingerprint
    );
}

#[test]
fn outbound_federation_profiles_are_source_bound_permitted_and_policy_bound() {
    use acteon_core::{PrincipalIdentity, PrincipalKind, ResourceKind, ResourceRef};
    use acteon_governance::{RootBudgetLimits, context::AcceptedEffect};

    let registry = registry();
    let (mut configuration, _) = federation_config(&registry);
    let scope = &mut configuration.scopes[0];
    let source = PrincipalIdentity::new("agent/notifier", PrincipalKind::Agent).unwrap();
    let target = PrincipalIdentity::new("agent/remote-worker", PrincipalKind::Agent).unwrap();
    let agent_resource =
        ResourceRef::new(ResourceKind::Agent, "prod", "acme", "remote-worker").unwrap();
    let endpoint = ResourceRef::new(ResourceKind::Endpoint, "prod", "acme", "remote-api").unwrap();
    let signer = acteon_governance::federation::FederationEnvelopeSigner::from_secret([11; 32]);
    scope.federation.as_mut().unwrap().exports =
        vec![acteon_server::config::FederationExportConfig {
            id: "remote-worker".into(),
            source_agent_id: "notifier".into(),
            remote_origin: "https://remote.example".into(),
            remote_audience: "remote.example".into(),
            active_epoch: 1,
            epochs: vec![acteon_server::config::FederationExportEpochConfig {
                trust_id: "local-prod".into(),
                trust_revision: 1,
                key_id: "local-key-v1".into(),
                verifying_key: signer.verifying_key_hex(),
                signer_key_env: "ACTEON_TEST_FEDERATION_SIGNER".into(),
                issuer_epoch: 1,
                credential_env: "ACTEON_TEST_FEDERATION_CREDENTIAL".into(),
                credential_broker: None,
                peer_capability: acteon_server::config::FederationPeerCapabilityConfig {
                    key_id: "remote-capability-v1".into(),
                    verifying_key:
                        acteon_governance::federation::FederationCapabilitySigner::from_secret(
                            [24; 32],
                        )
                        .verifying_key_hex(),
                    minimum_issuer_epoch: 1,
                    max_clock_skew_ms: 30_000,
                    protocol_revision: "acteon-federation-v1".into(),
                    authentication_scheme: "bearer".into(),
                    require_peer_finality: false,
                },
                grant: acteon_governance::federation::FederationGrantCeiling {
                    source: source.clone(),
                    target,
                    agent_resource: agent_resource.clone(),
                    binding_digest: "b".repeat(64),
                    skill: "triage".into(),
                    ingress_effect: AcceptedEffect {
                        operation: "agent.invoke".into(),
                        resources: vec![agent_resource, endpoint.clone()],
                    },
                    effects: vec![AcceptedEffect {
                        operation: "provider.execute".into(),
                        resources: vec![endpoint],
                    }],
                    limits: RootBudgetLimits {
                        max_units: 3,
                        max_concurrent: 1,
                        deadline_ms: scope.credential_limits.deadline_ms,
                    },
                    max_depth: 2,
                },
            }],
            max_lifetime_ms: 60_000,
            timeout_ms: 2_000,
            internal_hosts: vec![],
        }];
    scope
        .permits
        .iter_mut()
        .find(|permit| permit.id == "worker-provider")
        .unwrap()
        .federation_exports
        .push("remote-worker".into());

    let prepared = registry
        .prepare(&configuration, ("auth-control", "deployment"), &[8; 32])
        .unwrap();
    assert!(
        prepared[0]
            .agent_service_direct_effects("notifier")
            .unwrap()
            .iter()
            .any(|effect| effect.operation == "federation.export")
    );

    let mut rotated = configuration.clone();
    let rotated_export = &mut rotated.scopes[0].federation.as_mut().unwrap().exports[0];
    let next_signer =
        acteon_governance::federation::FederationEnvelopeSigner::from_secret([12; 32]);
    let mut next_epoch = rotated_export.epochs[0].clone();
    next_epoch.trust_revision = 2;
    next_epoch.key_id = "local-key-v2".into();
    next_epoch.verifying_key = next_signer.verifying_key_hex();
    next_epoch.signer_key_env = "ACTEON_TEST_FEDERATION_SIGNER_V2".into();
    next_epoch.issuer_epoch = 2;
    next_epoch.credential_env = "ACTEON_TEST_FEDERATION_CREDENTIAL_V2".into();
    next_epoch.grant.binding_digest = "c".repeat(64);
    rotated_export.epochs.push(next_epoch);
    rotated_export.active_epoch = 2;
    let rotated_prepared = registry
        .prepare(&rotated, ("auth-control", "deployment"), &[8; 32])
        .unwrap();
    assert_ne!(
        rotated_prepared[0].policy_fingerprint(),
        prepared[0].policy_fingerprint()
    );
    let mut rollback = rotated.clone();
    rollback.scopes[0].federation.as_mut().unwrap().exports[0].active_epoch = 1;
    assert!(
        registry
            .prepare(&rollback, ("auth-control", "deployment"), &[8; 32])
            .is_err()
    );

    let mut unpermitted = configuration.clone();
    unpermitted.scopes[0].permits[1].federation_exports.clear();
    assert!(
        registry
            .prepare(&unpermitted, ("auth-control", "deployment"), &[8; 32])
            .is_err()
    );

    let mut outbound_only = configuration.clone();
    let federation = outbound_only.scopes[0].federation.as_mut().unwrap();
    federation.trusts.clear();
    federation.peers.clear();
    outbound_only.scopes[0].managers[0].can_manage_federation = false;
    outbound_only.scopes[0].managers[0]
        .federation_trust_ids
        .clear();
    registry
        .prepare(&outbound_only, ("auth-control", "deployment"), &[8; 32])
        .unwrap();

    let mut changed = configuration;
    changed.scopes[0].federation.as_mut().unwrap().exports[0].remote_audience =
        "other.example".into();
    assert_ne!(
        registry
            .prepare(&changed, ("auth-control", "deployment"), &[8; 32])
            .unwrap()[0]
            .policy_fingerprint(),
        prepared[0].policy_fingerprint()
    );
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn configured_peer_and_manager_bind_federation_import_and_signed_dispatch() {
    use acteon_core::{
        FederationTrustDeclaration, PublishFederationTrustRequest, RevokeFederationTrustRequest,
    };
    use acteon_governance::federation::{
        FederationEnvelope, FederationImportReference, FederationInvocation,
    };

    let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let registry = registry();
    let (configuration, signer) = federation_config(&registry);
    let trust = configuration.scopes[0].federation.as_ref().unwrap().trusts[0].clone();
    let shape = trust.approved[0].clone();
    let runtime = Arc::new(runtime(&registry, &configuration, state.clone()).await);
    let authority = authority(state.clone()).await;
    let provider = Arc::new(
        AuthProvider::new_with_scope_projection(
            &federation_auth(),
            state.clone(),
            authority,
            runtime.projectors(),
        )
        .await
        .unwrap(),
    );
    let manager = proof(provider.clone()).await;
    let peer = proof_with_secret(provider.clone(), "remote-secret").await;
    let public_trust: FederationTrustDeclaration =
        serde_json::from_value(serde_json::to_value(&trust).unwrap()).unwrap();
    let router = history_router(state.clone(), runtime.clone(), provider);
    let publication = PublishFederationTrustRequest {
        namespace: "prod".into(),
        tenant: "acme".into(),
        change_id: "publish-remote-prod-v1".into(),
        expected_revision: 0,
        trust: public_trust,
        reason: "reviewed foreign production domain".into(),
    };
    let publication_body = serde_json::to_vec(&http_input(&publication)).unwrap();
    let denied_publication = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/governance/federation/trusts")
                .header("authorization", "Bearer remote-secret")
                .header("content-type", "application/json")
                .body(Body::from(publication_body.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(denied_publication.status(), 403);
    let accepted_publication = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/governance/federation/trusts")
                .header("authorization", "Bearer operator-secret")
                .header("content-type", "application/json")
                .body(Body::from(publication_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(accepted_publication.status(), 200);
    let now = chrono::Utc::now().timestamp_millis();
    let mut envelope_limits = shape.limits.clone();
    envelope_limits.deadline_ms = now + 30_000;
    let envelope = FederationEnvelope::new(
        "remote-envelope-1",
        &trust.id,
        trust.revision,
        &trust.foreign_domain,
        &trust.local_audience,
        &trust.key_id,
        1,
        now,
        now,
        now + 30_000,
        shape.source.clone(),
        shape.target.clone(),
        shape.agent_resource.clone(),
        &shape.binding_digest,
        &shape.skill,
        shape.ingress_effect.clone(),
        shape.effects.clone(),
        envelope_limits.clone(),
        shape.max_depth,
    );
    let signed_envelope = signer.sign(&envelope).unwrap();
    assert!(matches!(
        runtime
            .import_federation_envelope(FederationImportAdmission {
                namespace: "prod",
                tenant: "acme",
                signed: &signed_envelope,
                authentication: &manager,
            })
            .await,
        Err(ManagementError::Forbidden)
    ));
    let receipt = runtime
        .import_federation_envelope(FederationImportAdmission {
            namespace: "prod",
            tenant: "acme",
            signed: &signed_envelope,
            authentication: &peer,
        })
        .await
        .unwrap();
    assert_eq!(receipt.import_id, envelope.id);
    assert_eq!(receipt.target, shape.target);
    assert!(!receipt.execution_started);
    let http_envelope = FederationEnvelope::new(
        "remote-envelope-http",
        &trust.id,
        trust.revision,
        &trust.foreign_domain,
        &trust.local_audience,
        &trust.key_id,
        1,
        now,
        now,
        now + 30_000,
        shape.source.clone(),
        shape.target.clone(),
        shape.agent_resource.clone(),
        &shape.binding_digest,
        &shape.skill,
        shape.ingress_effect.clone(),
        shape.effects.clone(),
        envelope_limits.clone(),
        shape.max_depth,
    );
    let signed_http = signer.sign(&http_envelope).unwrap();
    let request_body =
        serde_json::to_vec(&http_input(&json!({"envelope": signed_http.clone()}))).unwrap();
    let malformed_body = serde_json::to_vec(&http_input(&json!({
        "envelope": {
            "payload": signed_http.payload,
            "signature": "A".repeat(128),
        }
    })))
    .unwrap();
    let denied = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/a2a/federation/envelopes:import")
                .header("authorization", "Bearer operator-secret")
                .header("content-type", "application/json")
                .body(Body::from(request_body.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(denied.status(), 403);
    let malformed = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/a2a/federation/envelopes:import")
                .header("authorization", "Bearer remote-secret")
                .header("content-type", "application/json")
                .body(Body::from(malformed_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(malformed.status(), 400);
    let accepted = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/a2a/federation/envelopes:import")
                .header("authorization", "Bearer remote-secret")
                .header("content-type", "application/json")
                .body(Body::from(request_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(accepted.status(), 200);
    let accepted_body = axum::body::to_bytes(accepted.into_body(), 64 * 1024)
        .await
        .unwrap();
    let accepted_receipt: acteon_core::FederationImportReceipt =
        serde_json::from_slice(&accepted_body).unwrap();
    assert_eq!(accepted_receipt.import_id, http_envelope.id);
    assert!(!accepted_receipt.execution_started);
    let message = json!({
        "messageId": "remote-message-1",
        "role": "user",
        "parts": [{"text": "notify the responder"}]
    });
    let typed_message: acteon_core::TaskMessage = serde_json::from_value(message.clone()).unwrap();
    let mismatched_message = acteon_core::TaskMessage::text(
        "remote-message-other",
        acteon_core::TaskRole::User,
        "different signed request",
    );
    let invocation = signer
        .sign_invocation(&FederationInvocation::new(
            "remote-invocation-http",
            FederationImportReference {
                id: accepted_receipt.import_id.clone(),
                envelope_digest: accepted_receipt.envelope_digest.clone(),
            },
            mismatched_message,
            now,
            now + 30_000,
        ))
        .unwrap();
    let invocation_body = serde_json::to_vec(&http_input(&json!({
        "invocation": invocation,
        "message": message,
    })))
    .unwrap();
    let denied_manager_invocation = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/a2a/federation/agents/notifier/v1/message:send")
                .header("authorization", "Bearer operator-secret")
                .header("content-type", "application/json")
                .body(Body::from(invocation_body.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(denied_manager_invocation.status(), 403);
    let denied_input_mismatch = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/a2a/federation/agents/notifier/v1/message:send")
                .header("authorization", "Bearer remote-secret")
                .header("content-type", "application/json")
                .body(Body::from(invocation_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(denied_input_mismatch.status(), 409);
    let invalid_signature_body = serde_json::to_vec(&http_input(&json!({
        "invocation": {"payload": signer.sign_invocation(&FederationInvocation::new(
            "remote-invocation-invalid-signature",
            FederationImportReference {
                id: accepted_receipt.import_id.clone(),
                envelope_digest: accepted_receipt.envelope_digest.clone(),
            },
            typed_message.clone(),
            now,
            now + 30_000,
        )).unwrap().payload, "signature": "0".repeat(128)},
        "message": message,
    })))
    .unwrap();
    let denied_signature = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/a2a/federation/agents/notifier/v1/message:send")
                .header("authorization", "Bearer remote-secret")
                .header("content-type", "application/json")
                .body(Body::from(invalid_signature_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(denied_signature.status(), 403);
    let snapshot = AuthorityCoordinator::connect(state.clone(), "prod", "acme")
        .await
        .unwrap()
        .snapshot()
        .await
        .unwrap();
    assert_eq!(snapshot.federation_imports.len(), 2);
    assert!(snapshot.starts.is_empty());
    assert!(
        snapshot
            .roots
            .get(&receipt.root_id)
            .is_some_and(|root| root.accepted_context.is_none())
    );
    let valid_invocation = signer
        .sign_invocation(&FederationInvocation::new(
            "remote-invocation-valid",
            FederationImportReference {
                id: accepted_receipt.import_id.clone(),
                envelope_digest: accepted_receipt.envelope_digest.clone(),
            },
            typed_message,
            now,
            now + 30_000,
        ))
        .unwrap();
    let dispatched = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/a2a/federation/agents/notifier/v1/message:send")
                .header("authorization", "Bearer remote-secret")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::to_vec(&http_input(&json!({
                        "invocation": valid_invocation,
                        "message": message,
                    })))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(dispatched.status(), 200);
    let task: acteon_core::Task = serde_json::from_slice(
        &axum::body::to_bytes(dispatched.into_body(), 2 * 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_ne!(task.id, "");
    let after_dispatch = AuthorityCoordinator::connect(state.clone(), "prod", "acme")
        .await
        .unwrap()
        .snapshot()
        .await
        .unwrap();
    assert_eq!(after_dispatch.starts.len(), 1);
    let revocation = RevokeFederationTrustRequest {
        namespace: "prod".into(),
        tenant: "acme".into(),
        change_id: "revoke-remote-prod".into(),
        trust_id: trust.id.clone(),
        expected_revision: trust.revision,
        reason: "peer offboarded".into(),
    };
    let accepted_revocation = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/governance/federation/trusts/revoke")
                .header("authorization", "Bearer operator-secret")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::to_vec(&http_input(&revocation)).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(accepted_revocation.status(), 200);
    let later = FederationEnvelope::new(
        "remote-envelope-2",
        trust.id,
        trust.revision,
        trust.foreign_domain,
        trust.local_audience,
        trust.key_id,
        1,
        now,
        now,
        now + 30_000,
        shape.source,
        shape.target,
        shape.agent_resource,
        shape.binding_digest,
        shape.skill,
        shape.ingress_effect,
        shape.effects,
        envelope_limits,
        shape.max_depth,
    );
    assert!(matches!(
        runtime
            .import_federation_envelope(FederationImportAdmission {
                namespace: "prod",
                tenant: "acme",
                signed: &signer.sign(&later).unwrap(),
                authentication: &peer,
            })
            .await,
        Err(ManagementError::Forbidden)
    ));
}

#[tokio::test]
async fn captured_operator_proof_cannot_outlive_role_revocation() {
    let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let registry = registry();
    let runtime = runtime(&registry, &config(), state.clone()).await;
    let mut tables = auth();
    let provider = Arc::new(
        AuthProvider::new_with_scope_projection(
            &tables,
            state.clone(),
            authority(state.clone()).await,
            runtime.projectors(),
        )
        .await
        .unwrap(),
    );
    let original = proof(provider.clone()).await;
    runtime
        .inspect_governance("prod", "acme", &original)
        .await
        .unwrap();
    tables.authority_revision = Some(2);
    tables.api_keys[0].role = "viewer".into();
    provider.reload(&tables).await.unwrap();
    assert!(matches!(
        runtime.intervene_governance(revoke(), &original).await,
        Err(ManagementError::Forbidden)
    ));
    let current = proof(provider).await;
    assert!(matches!(
        runtime.intervene_governance(revoke(), &current).await,
        Err(ManagementError::Forbidden)
    ));
    let state = AuthorityCoordinator::connect(state, "prod", "acme")
        .await
        .unwrap()
        .snapshot()
        .await
        .unwrap();
    assert!(!state.changes.contains_key("stale-request"));
    assert!(state.revoked_subjects.is_empty());
}

#[tokio::test]
async fn old_replica_cannot_apply_newly_narrowed_management_policy() {
    let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let registry = registry();
    let original_config = config();
    let original_runtime = runtime(&registry, &original_config, state.clone()).await;
    let authority = authority(state.clone()).await;
    let mut tables = auth();
    let provider = Arc::new(
        AuthProvider::new_with_scope_projection(
            &tables,
            state.clone(),
            authority.clone(),
            original_runtime.projectors(),
        )
        .await
        .unwrap(),
    );
    let old_proof = proof(provider).await;
    let mut narrowed = original_config.clone();
    narrowed.scopes[0].bootstrap = false;
    narrowed.scopes[0].managers[0].can_intervene = false;
    let current_runtime = runtime(&registry, &narrowed, state.clone()).await;
    tables.authority_revision = Some(2);
    let provider = Arc::new(
        AuthProvider::new_with_scope_projection(
            &tables,
            state.clone(),
            authority,
            current_runtime.projectors(),
        )
        .await
        .unwrap(),
    );
    let current_proof = proof(provider).await;
    assert!(matches!(
        original_runtime
            .intervene_governance(revoke(), &old_proof)
            .await,
        Err(ManagementError::Forbidden)
    ));
    assert!(matches!(
        original_runtime
            .intervene_governance(revoke(), &current_proof)
            .await,
        Err(ManagementError::Forbidden)
    ));
    assert!(matches!(
        current_runtime
            .intervene_governance(revoke(), &current_proof)
            .await,
        Err(ManagementError::Forbidden)
    ));
    let state = AuthorityCoordinator::connect(state, "prod", "acme")
        .await
        .unwrap()
        .snapshot()
        .await
        .unwrap();
    assert!(!state.changes.contains_key("stale-request"));
    assert!(state.revoked_subjects.is_empty());
}

#[tokio::test]
async fn ordinary_governance_management_does_not_grant_workforce_management() {
    let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let registry = registry();
    let runtime = runtime(&registry, &config(), state.clone()).await;
    let provider = Arc::new(
        AuthProvider::new_with_scope_projection(
            &auth(),
            state.clone(),
            authority(state.clone()).await,
            runtime.projectors(),
        )
        .await
        .unwrap(),
    );
    let original = proof(provider).await;
    runtime
        .inspect_governance("prod", "acme", &original)
        .await
        .unwrap();
    assert!(matches!(
        runtime.inspect_workforce("prod", "acme", &original).await,
        Err(ManagementError::Forbidden)
    ));
    assert!(matches!(
        runtime
            .change_workforce(team_change("not-authorized"), &original)
            .await,
        Err(ManagementError::Forbidden)
    ));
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
async fn workforce_proof_does_not_survive_current_role_offboarding() {
    let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let registry = registry();
    let runtime = runtime(&registry, &workforce_config(), state.clone()).await;
    let mut tables = auth();
    let provider = Arc::new(
        AuthProvider::new_with_scope_projection(
            &tables,
            state.clone(),
            authority(state.clone()).await,
            runtime.projectors(),
        )
        .await
        .unwrap(),
    );
    let original = proof(provider.clone()).await;
    runtime
        .inspect_workforce("prod", "acme", &original)
        .await
        .unwrap();
    tables.authority_revision = Some(2);
    tables.api_keys[0].role = "viewer".into();
    provider.reload(&tables).await.unwrap();
    assert!(matches!(
        runtime
            .change_workforce(team_change("offboarded"), &original)
            .await,
        Err(ManagementError::Forbidden)
    ));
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
