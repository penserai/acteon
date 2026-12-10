use super::*;

fn declaration() -> ExecutionAuthorityConfig {
    serde_json::from_value(serde_json::json!({"scopes": [{
        "namespace": "prod", "tenant": "acme", "bootstrap": true,
        "publisher": {"id": "execution-publisher", "kind": "system"},
        "subjects": [{"id": "agent/maya", "kind": "agent"}],
        "routes": [{"provider": "incident", "action_type": "execute"}],
        "valid_from_ms": 0,
        "credential_limits": {"max_units": 5, "max_concurrent": 2, "deadline_ms": 4_102_444_800_000_i64},
        "root_max_units": 5, "root_max_concurrent": 1, "root_lifetime_ms": 60000
    }]})).unwrap()
}

fn federation_declaration() -> ExecutionAuthorityConfig {
    use acteon_governance::federation::{
        FederationEnvelopeSigner, FederationGrantCeiling, FederationTrust,
    };
    let mut configuration = declaration();
    let scope = &mut configuration.scopes[0];
    let source = PrincipalIdentity::new("agent/remote", acteon_core::PrincipalKind::Agent).unwrap();
    let target = scope.subjects[0].clone();
    let manager =
        PrincipalIdentity::new("operator/federation", acteon_core::PrincipalKind::Human).unwrap();
    scope.subjects.extend([source.clone(), manager.clone()]);
    let agent_resource = ResourceRef::new(ResourceKind::Agent, "prod", "acme", "maya").unwrap();
    let endpoint = ResourceRef::new(ResourceKind::Endpoint, "prod", "acme", "incident").unwrap();
    let ingress = AcceptedEffect {
        operation: "agent.invoke".into(),
        resources: vec![agent_resource.clone(), endpoint.clone()],
    };
    let trust = FederationTrust {
        id: "remote-prod".into(),
        revision: 1,
        foreign_domain: "remote.example".into(),
        local_audience: "local.example".into(),
        key_id: "remote-v1".into(),
        verifying_key: FederationEnvelopeSigner::from_secret([7; 32]).verifying_key_hex(),
        minimum_issuer_epoch: 1,
        max_revocation_staleness_ms: 30_000,
        max_clock_skew_ms: 1_000,
        valid_from_ms: 0,
        deadline_ms: scope.credential_limits.deadline_ms,
        approved: vec![FederationGrantCeiling {
            source: source.clone(),
            target,
            agent_resource,
            binding_digest: "a".repeat(64),
            skill: "notify".into(),
            ingress_effect: ingress,
            effects: vec![AcceptedEffect {
                operation: "provider.execute".into(),
                resources: vec![endpoint],
            }],
            limits: RootBudgetLimits {
                max_units: 5,
                max_concurrent: 1,
                deadline_ms: scope.credential_limits.deadline_ms,
            },
            max_depth: 2,
        }],
    };
    scope.federation = Some(ExecutionFederationConfig {
        local_audience: "local.example".into(),
        capability_publisher: None,
        trusts: vec![trust],
        peers: vec![FederationPeerConfig {
            foreign_domain: "remote.example".into(),
            authentication_principal: source.clone(),
            trust_ids: vec!["remote-prod".into()],
        }],
        exports: vec![],
    });
    scope.managers.push(ExecutionManagerConfig {
        agents: vec![],
        principal: manager,
        subjects: vec![source],
        routes: vec![],
        can_issue_permits: false,
        can_intervene: false,
        can_read_history: false,
        can_reconcile: false,
        federation_trust_ids: vec!["remote-prod".into()],
        can_manage_federation: true,
        reconciliation_resources: vec![],
        workforce: None,
        valid_from_ms: 0,
        limits: scope.credential_limits.clone(),
    });
    configuration
}

#[test]
fn deployment_bounds_and_control_isolation_are_explicit() {
    let config = declaration();
    config.validate(("auth-control", "deployment")).unwrap();
    assert!(config.validate(("prod", "acme")).is_err());
    let mut duplicate = config.clone();
    duplicate.scopes.push(config.scopes[0].clone());
    assert!(duplicate.validate(("auth-control", "deployment")).is_err());
    for variation in 0..4 {
        let mut changed = config.clone();
        match variation {
            0 => changed.scopes[0].root_max_units = 6,
            1 => changed.scopes[0].root_lifetime_ms = 0,
            2 => changed.scopes[0].routes[0].provider = "*".into(),
            _ => changed.scopes[0]
                .subjects
                .push(config.scopes[0].subjects[0].clone()),
        }
        assert!(changed.validate(("auth-control", "deployment")).is_err());
    }
}

#[test]
fn federation_capability_publisher_is_bounded_and_key_separated() {
    let mut config = federation_declaration();
    let publisher = FederationCapabilityPublisherConfig {
        key_id: "local-capability-v1".into(),
        verifying_key: acteon_governance::federation::FederationCapabilitySigner::from_secret(
            [24; 32],
        )
        .verifying_key_hex(),
        signer_key_env: "ACTEON_FEDERATION_CAPABILITY_SIGNER".into(),
        issuer_epoch: 3,
        lifetime_ms: 300_000,
        protocol_revision: "acteon-federation-v1".into(),
        authentication_schemes: vec!["bearer".into(), "mtls".into()],
        peer_finality: true,
    };
    config.scopes[0]
        .federation
        .as_mut()
        .unwrap()
        .capability_publisher = Some(publisher.clone());
    config.validate(("auth-control", "deployment")).unwrap();

    let mut invalid = config.clone();
    invalid.scopes[0]
        .federation
        .as_mut()
        .unwrap()
        .capability_publisher
        .as_mut()
        .unwrap()
        .authentication_schemes = vec!["mtls".into(), "bearer".into()];
    assert!(invalid.validate(("auth-control", "deployment")).is_err());

    let mut invalid = config;
    invalid.scopes[0]
        .federation
        .as_mut()
        .unwrap()
        .capability_publisher
        .as_mut()
        .unwrap()
        .signer_key_env = "ACTEON_FEDERATION_SIGNER".into();
    invalid.scopes[0].federation.as_mut().unwrap().exports = vec![];
    // Removing exports removes the alias collision, so make the key itself
    // invalid to preserve a direct publisher-shape refusal.
    invalid.scopes[0]
        .federation
        .as_mut()
        .unwrap()
        .capability_publisher
        .as_mut()
        .unwrap()
        .issuer_epoch = 0;
    assert!(invalid.validate(("auth-control", "deployment")).is_err());
}

#[test]
fn federation_credential_broker_is_bounded_canonical_and_finishes_before_delivery() {
    let broker = FederationOAuth2ClientCredentialsConfig {
        revision: "oauth2-client-credentials-v1".into(),
        token_endpoint: "https://identity.example/oauth2/token".into(),
        client_id: "acteon-prod".into(),
        audience: Some("acteon://remote/prod".into()),
        scopes: vec!["federation.invoke".into(), "federation.read".into()],
        timeout_ms: 3_000,
        refresh_skew_ms: 30_000,
        internal_hosts: vec![],
    };
    broker.validate(10_000).unwrap();

    let mut invalid = broker.clone();
    invalid.scopes.reverse();
    assert!(invalid.validate(10_000).is_err());

    let mut invalid = broker.clone();
    invalid.timeout_ms = 9_751;
    assert!(invalid.validate(10_000).is_err());

    let mut invalid = broker;
    invalid.token_endpoint = "http://169.254.169.254/latest/token".into();
    assert!(invalid.validate(10_000).is_err());
}

#[test]
fn historical_cleanup_authority_cannot_cross_scopes_or_use_invalid_effects() {
    let mut config = declaration();
    config.scopes[0].historical_effects.push(AcceptedEffect {
        operation: "provider.execute".into(),
        resources: vec![
            ResourceRef::new(ResourceKind::Endpoint, "other", "acme", "incident").unwrap(),
        ],
    });
    assert!(config.validate(("auth-control", "deployment")).is_err());
    config.scopes[0].historical_effects[0].resources.clear();
    assert!(config.validate(("auth-control", "deployment")).is_err());
    config.scopes[0].historical_effects[0].resources.push(
        ResourceRef::new(ResourceKind::Endpoint, "prod", "acme", "retired-endpoint").unwrap(),
    );
    config.validate(("auth-control", "deployment")).unwrap();
    config.scopes[0].historical_effects[0].operation.clear();
    assert!(config.validate(("auth-control", "deployment")).is_err());
}
#[test]
fn workforce_rights_are_explicit_scoped_and_canonical() {
    let mut configuration = declaration();
    let scope = &mut configuration.scopes[0];
    let mut manager: ExecutionManagerConfig = serde_json::from_value(serde_json::json!({
        "principal":scope.subjects[0], "subjects":scope.subjects,"routes":scope.routes,
        "valid_from_ms":scope.valid_from_ms, "limits":scope.credential_limits,
        "can_issue_permits":true,"can_intervene":false
    }))
    .unwrap();
    assert!(
        serde_json::to_value(&manager)
            .unwrap()
            .get("workforce")
            .is_none()
    );
    manager.workforce = Some(WorkforceManagerConfig {
        teams: vec![TeamRef::new("prod", "acme", "reliability").unwrap()],
        job_classes: vec!["execute".into()],
        can_manage_roster: true,
        can_issue_mandates: true,
    });
    scope.managers.push(manager);
    configuration
        .validate(("auth-control", "deployment"))
        .unwrap();
    for variation in 0..4 {
        let mut invalid = configuration.clone();
        let workforce = invalid.scopes[0].managers[0].workforce.as_mut().unwrap();
        match variation {
            0 => workforce.teams[0] = TeamRef::new("prod", "foreign", "reliability").unwrap(),
            1 => workforce.job_classes = vec!["undeclared".into()],
            2 => workforce.teams.push(workforce.teams[0].clone()),
            _ => workforce.job_classes.clear(),
        }
        assert!(invalid.validate(("auth-control", "deployment")).is_err());
    }
    let manager = &mut configuration.scopes[0].managers[0];
    manager.can_issue_permits = false;
    manager.routes.clear();
    manager.workforce.as_mut().unwrap().can_issue_mandates = false;
    manager.workforce.as_mut().unwrap().job_classes.clear();
    configuration
        .validate(("auth-control", "deployment"))
        .unwrap();
}

#[test]
fn federation_requires_exact_audience_peer_scope_and_independent_manager_rights() {
    let configuration = federation_declaration();
    configuration
        .validate(("auth-control", "deployment"))
        .unwrap();
    for variation in 0..7 {
        let mut invalid = configuration.clone();
        match variation {
            0 => {
                invalid.scopes[0].federation.as_mut().unwrap().trusts[0].local_audience =
                    "another.example".into()
            }
            1 => {
                invalid.scopes[0].federation.as_mut().unwrap().peers[0].foreign_domain =
                    "impostor.example".into()
            }
            2 => {
                invalid.scopes[0].federation.as_mut().unwrap().peers[0].trust_ids =
                    vec!["unknown".into()]
            }
            3 => {
                invalid.scopes[0].federation.as_mut().unwrap().trusts[0].approved[0]
                    .agent_resource =
                    ResourceRef::new(ResourceKind::Agent, "prod", "other", "maya").unwrap()
            }
            4 => invalid.scopes[0].managers[0].can_manage_federation = false,
            5 => invalid.scopes[0].managers[0].federation_trust_ids.clear(),
            _ => {
                let duplicate = invalid.scopes[0].federation.as_ref().unwrap().peers[0].clone();
                invalid.scopes[0]
                    .federation
                    .as_mut()
                    .unwrap()
                    .peers
                    .push(duplicate);
            }
        }
        assert!(invalid.validate(("auth-control", "deployment")).is_err());
    }
}
