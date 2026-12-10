use super::*;

#[tokio::test]
async fn restricted_remote_cancel_is_durable_and_can_reconcile_by_observation() {
    let f = Fixture::new().await;
    let adapter = Arc::new(TransportAdapter::new(
        &f.binding,
        PeerSubmissionCapability::AtMostOnce,
        0,
    ));
    let transport = peer_transport(&f, adapter.clone());
    let accepted = transport
        .submit(
            &f.registry,
            "responder",
            "notify",
            &f.parent,
            &permits("caller"),
            &peer_message("diagnose"),
        )
        .await
        .unwrap();
    adapter.outcome.store(13, Ordering::SeqCst);
    let restricted = transport
        .cancel_task(
            &f.registry,
            "responder",
            "notify",
            &f.parent,
            &permits("caller"),
            accepted.submission_id,
        )
        .await
        .unwrap();
    assert!(matches!(
        restricted.status,
        PeerCancelStatus::Restricted { task } if task.status.state == TaskState::Submitted
    ));
    assert_eq!(adapter.cancellation_calls.load(Ordering::SeqCst), 1);

    adapter.outcome.store(5, Ordering::SeqCst);
    let still_restricted = transport
        .cancel_task(
            &f.registry,
            "responder",
            "notify",
            &f.parent,
            &permits("caller"),
            accepted.submission_id,
        )
        .await
        .unwrap();
    assert!(matches!(
        still_restricted.status,
        PeerCancelStatus::Restricted { task } if task.status.state == TaskState::Working
    ));
    adapter.outcome.store(6, Ordering::SeqCst);
    let reconciled = transport
        .cancel_task(
            &f.registry,
            "responder",
            "notify",
            &f.parent,
            &permits("caller"),
            accepted.submission_id,
        )
        .await
        .unwrap();
    assert!(matches!(
        reconciled.status,
        PeerCancelStatus::Reconciled { task } if task.status.state == TaskState::Completed
    ));
    assert_eq!(adapter.cancellation_calls.load(Ordering::SeqCst), 1);
    assert_eq!(adapter.observation_calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn remote_cancel_preserves_definitive_unsupported_and_rejected_outcomes() {
    for (outcome, expected) in [(10, "unsupported"), (11, "rejected")] {
        let f = Fixture::new().await;
        let adapter = Arc::new(TransportAdapter::new(
            &f.binding,
            PeerSubmissionCapability::AtMostOnce,
            0,
        ));
        let transport = peer_transport(&f, adapter.clone());
        let accepted = transport
            .submit(
                &f.registry,
                "responder",
                "notify",
                &f.parent,
                &permits("caller"),
                &peer_message("diagnose"),
            )
            .await
            .unwrap();
        adapter.outcome.store(outcome, Ordering::SeqCst);
        let receipt = transport
            .cancel_task(
                &f.registry,
                "responder",
                "notify",
                &f.parent,
                &permits("caller"),
                accepted.submission_id,
            )
            .await
            .unwrap();
        assert!(match receipt.status {
            PeerCancelStatus::Unsupported => expected == "unsupported",
            PeerCancelStatus::Rejected { ref code } => {
                expected == "rejected" && code == "remote_cancel_denied"
            }
            _ => false,
        });
        assert_eq!(adapter.cancellation_calls.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn ambiguous_peer_submission_requires_explicit_qualified_replay() {
    let f = Fixture::new().await;
    let adapter = Arc::new(TransportAdapter::new(
        &f.binding,
        PeerSubmissionCapability::VerifiedIdempotent,
        1,
    ));
    let transport = peer_transport(&f, adapter.clone());
    let message = peer_message("diagnose");
    let uncertain = transport
        .submit(
            &f.registry,
            "responder",
            "notify",
            &f.parent,
            &permits("caller"),
            &message,
        )
        .await
        .unwrap();
    assert!(matches!(uncertain.status, PeerSendStatus::Uncertain));
    assert_eq!(adapter.calls.load(Ordering::SeqCst), 1);
    adapter.outcome.store(0, Ordering::SeqCst);
    let accepted = transport
        .replay_idempotent(
            &f.registry,
            "responder",
            "notify",
            &f.parent,
            &permits("caller"),
            &message,
        )
        .await
        .unwrap();
    assert_eq!(accepted.submission_id, uncertain.submission_id);
    assert!(matches!(accepted.status, PeerSendStatus::Accepted { .. }));
    assert_eq!(adapter.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn send_time_authority_and_at_most_once_ambiguity_fail_closed() {
    let f = Fixture::new().await;
    let adapter = Arc::new(TransportAdapter::new(
        &f.binding,
        PeerSubmissionCapability::AtMostOnce,
        1,
    ));
    let transport = peer_transport(&f, adapter.clone());
    let message = peer_message("diagnose");
    assert!(matches!(
        transport
            .replay_idempotent(
                &f.registry,
                "responder",
                "notify",
                &f.parent,
                &permits("caller"),
                &message
            )
            .await,
        Err(PeerTransportError::Refused)
    ));
    let mut suspended = live_agent(&f.clock);
    suspended.admin_state = acteon_core::AgentAdminState::Suspended;
    publish_registry(f.store.as_ref(), &suspended, &card()).await;
    assert!(matches!(
        transport
            .submit(
                &f.registry,
                "responder",
                "notify",
                &f.parent,
                &permits("caller"),
                &message
            )
            .await,
        Err(PeerTransportError::Refused)
    ));
    publish_registry(f.store.as_ref(), &live_agent(&f.clock), &card()).await;
    f.retire().await;
    assert!(matches!(
        transport
            .submit(
                &f.registry,
                "responder",
                "notify",
                &f.parent,
                &permits("caller"),
                &message
            )
            .await,
        Err(PeerTransportError::Refused)
    ));
    assert_eq!(adapter.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn concurrent_submission_has_one_sender_and_malformed_acceptance_is_uncertain() {
    let f = Fixture::new().await;
    let adapter = Arc::new(TransportAdapter::new(
        &f.binding,
        PeerSubmissionCapability::AtMostOnce,
        0,
    ));
    let transport = peer_transport(&f, adapter.clone());
    let message = peer_message("diagnose");
    let parent_permits = permits("caller");
    let (left, right) = tokio::join!(
        transport.submit(
            &f.registry,
            "responder",
            "notify",
            &f.parent,
            &parent_permits,
            &message
        ),
        transport.submit(
            &f.registry,
            "responder",
            "notify",
            &f.parent,
            &parent_permits,
            &message
        ),
    );
    assert!(left.is_ok() && right.is_ok());
    assert_eq!(adapter.calls.load(Ordering::SeqCst), 1);

    let other = Fixture::new().await;
    let malformed = Arc::new(TransportAdapter::new(
        &other.binding,
        PeerSubmissionCapability::AtMostOnce,
        3,
    ));
    let receipt = peer_transport(&other, malformed)
        .submit(
            &other.registry,
            "responder",
            "notify",
            &other.parent,
            &permits("caller"),
            &message,
        )
        .await
        .unwrap();
    assert!(matches!(receipt.status, PeerSendStatus::Uncertain));

    let timeout_fixture = Fixture::new().await;
    let slow = Arc::new(TransportAdapter::new(
        &timeout_fixture.binding,
        PeerSubmissionCapability::AtMostOnce,
        4,
    ));
    let timeout_transport = DurablePeerTransport::new_trusted(
        PeerTransportDependencies {
            state: timeout_fixture.store.clone(),
            coordinator: timeout_fixture.coordinator.clone(),
            clock: Arc::new(timeout_fixture.clock.clone()),
            encryptor: None,
        },
        slow.clone(),
        std::time::Duration::from_millis(1),
    )
    .unwrap();
    let timed_out = timeout_transport
        .submit(
            &timeout_fixture.registry,
            "responder",
            "notify",
            &timeout_fixture.parent,
            &permits("caller"),
            &message,
        )
        .await
        .unwrap();
    assert!(matches!(timed_out.status, PeerSendStatus::Uncertain));
    assert_eq!(slow.calls.load(Ordering::SeqCst), 1);
}
#[tokio::test]
async fn unaccepted_or_retired_service_grants_do_not_resolve_private_recipient() {
    let f = Fixture::new().await;
    let resolver = Resolver::new(&f);
    let ordinary = f
        .contexts
        .capture_credentialed_root(
            admission(&f.coordinator, "caller", vec![ingress()]).await,
            &permits("caller"),
            credential("caller"),
            limits(),
            &f.clock,
        )
        .await
        .unwrap();
    assert!(f.discover(&ordinary, &resolver).await.is_empty());
    assert_eq!(resolver.calls.load(Ordering::SeqCst), 0);
    f.retire().await;
    assert!(f.discover(&f.parent, &resolver).await.is_empty());
    assert_eq!(resolver.calls.load(Ordering::SeqCst), 0);
}
#[tokio::test]
async fn retirement_during_private_resolution_is_rechecked_without_allocating() {
    let f = Fixture::new().await;
    let mut resolver = Resolver::new(&f);
    resolver.retire = true;
    let before = f.coordinator.snapshot().await.unwrap();
    assert!(f.discover(&f.parent, &resolver).await.is_empty());
    assert_eq!(resolver.calls.load(Ordering::SeqCst), 1);
    let after = f.coordinator.snapshot().await.unwrap();
    assert_eq!(
        serde_json::to_value(before.roots).unwrap(),
        serde_json::to_value(after.roots).unwrap()
    );
    assert!(after.starts.is_empty());
}
#[tokio::test]
async fn expiry_during_private_resolution_uses_current_clock() {
    let f = Fixture::new().await;
    let mut resolver = Resolver::new(&f);
    resolver.expire = true;
    assert!(f.discover(&f.parent, &resolver).await.is_empty());
    assert_eq!(resolver.calls.load(Ordering::SeqCst), 1);
    assert!(f.coordinator.snapshot().await.unwrap().starts.is_empty());
}
#[tokio::test]
async fn recipient_revocation_and_source_offboarding_refuse_service_discovery() {
    for source in [false, true] {
        let f = Fixture::new().await;
        let resolver = Resolver::new(&f);
        f.coordinator
            .change(
                "offboard",
                AuthorityChange::RevokeSubject {
                    subject: if source { "caller" } else { "worker" }.into(),
                },
                "operator",
                "offboard",
            )
            .await
            .unwrap();
        assert!(f.discover(&f.parent, &resolver).await.is_empty());
        assert_eq!(resolver.calls.load(Ordering::SeqCst), usize::from(!source));
    }
}
#[test]
fn service_plan_approval_rejects_unqualified_effects_and_pins_direct_operations() {
    assert!(ApprovedServicePlan::new_trusted(vec![provider()], vec![ingress()]).is_err());
    assert!(
        ApprovedServicePlan::new_trusted(vec![provider(), provider()], vec![provider()]).is_err()
    );
    let approved_card = card();
    let base = ApprovedPeerBinding::new_trusted(
        &approved_card,
        actor("worker"),
        "notify",
        "https://peer.example/a2a",
        "rest",
        ingress(),
    )
    .unwrap();
    assert_ne!(
        binding(&approved_card, vec![provider()]).digest(),
        base.digest()
    );
    let outside = AcceptedEffect {
        operation: "provider.execute".into(),
        resources: vec![resource(ResourceKind::Provider, "outside")],
    };
    let plan = ApprovedServicePlan::new_trusted(vec![outside.clone()], vec![outside]).unwrap();
    assert!(
        ApprovedPeerBinding::new_service_trusted(
            &card(),
            actor("worker"),
            "notify",
            "https://peer.example/a2a",
            "rest",
            ingress(),
            plan
        )
        .is_err()
    );
}

#[tokio::test]
async fn narrowing_current_service_intent_refuses_private_resolution() {
    let f = Fixture::new().await;
    let resolver = Resolver::new(&f);
    let mut narrowed = f.grant.clone();
    narrowed.revision = 2;
    narrowed.effects[0].operation = "provider.inspect".into();
    publish_grant(&f.coordinator, narrowed, &f.clock).await;
    assert!(f.discover(&f.parent, &resolver).await.is_empty());
    assert_eq!(resolver.calls.load(Ordering::SeqCst), 0);
    assert!(f.coordinator.snapshot().await.unwrap().starts.is_empty());
}

#[test]
fn direct_operation_selection_is_part_of_service_binding_digest() {
    let approved_card = card();
    let execute = provider();
    let inspect = AcceptedEffect {
        operation: "provider.inspect".into(),
        resources: execute.resources.clone(),
    };
    let approve = |direct| {
        ApprovedPeerBinding::new_service_trusted(
            &approved_card,
            actor("worker"),
            "notify",
            "https://peer.example/a2a",
            "rest",
            ingress(),
            ApprovedServicePlan::new_trusted(vec![execute.clone(), inspect.clone()], direct)
                .unwrap(),
        )
        .unwrap()
    };
    let first = approve(vec![execute.clone()]);
    let second = approve(vec![inspect.clone()]);
    assert_ne!(first.digest(), second.digest());
    assert_eq!(first.service_plan().unwrap().direct_effects(), &[execute]);
    assert_eq!(first.service_plan().unwrap().intent().len(), 2);
}

#[tokio::test]
async fn approved_service_discovery_reads_actual_card_instead_of_presence_hint() {
    let f = Fixture::new().await;
    let agent_key = StateKey::new("city", "tenant", KeyKind::BusAgent, "responder");
    let card_key = StateKey::new("city", "tenant", KeyKind::BusAgentCard, "responder");
    let mut agent: Agent =
        serde_json::from_str(&f.store.get(&agent_key).await.unwrap().unwrap()).unwrap();
    let approved_card = f.store.get(&card_key).await.unwrap().unwrap();
    agent.has_agent_card = false;
    f.store
        .set(&agent_key, &serde_json::to_string(&agent).unwrap(), None)
        .await
        .unwrap();
    let before = serde_json::to_value(f.coordinator.snapshot().await.unwrap()).unwrap();
    let resolver = Resolver::new(&f);
    assert_eq!(f.discover(&f.parent, &resolver).await.len(), 1);
    // Removing the actual card must hide the candidate even with a true hint.
    agent.has_agent_card = true;
    f.store
        .set(&agent_key, &serde_json::to_string(&agent).unwrap(), None)
        .await
        .unwrap();
    f.store.delete(&card_key).await.unwrap();
    assert!(f.discover(&f.parent, &resolver).await.is_empty());
    // A changed card cannot borrow approval from either hint value.
    let mut changed: AgentCard = serde_json::from_str(&approved_card).unwrap();
    changed.name = "different unapproved card".into();
    f.store
        .set(&card_key, &serde_json::to_string(&changed).unwrap(), None)
        .await
        .unwrap();
    assert!(f.discover(&f.parent, &resolver).await.is_empty());
    f.store.set(&card_key, &approved_card, None).await.unwrap();
    f.retire().await;
    assert!(f.discover(&f.parent, &resolver).await.is_empty());
    // Discovery itself never allocates or spends an execution attempt.
    let after = f.coordinator.snapshot().await.unwrap();
    let prior: serde_json::Value = before;
    assert_eq!(serde_json::to_value(&after.roots).unwrap(), prior["roots"]);
    assert!(after.starts.is_empty());
}

#[tokio::test]
async fn source_peer_options_expose_only_safe_reviewed_registry_fields() {
    let f = Fixture::new().await;
    let allowed = vec!["responder".to_owned()];
    let options = f
        .registry
        .discover_source_options(
            "notify",
            &allowed,
            &f.coordinator,
            &f.parent,
            &permits("caller"),
            &f.clock,
        )
        .await
        .unwrap();
    assert_eq!(options.len(), 1);
    let option = &options[0];
    assert_eq!(option.agent_id, "responder");
    assert_eq!(option.skill, "notify");
    assert_eq!(option.description_untrusted, None);
    assert_eq!(option.binding_digest, f.binding.digest());
    assert_eq!(option.checked_at_ms, f.clock.now().timestamp_millis());
    assert!(
        f.registry
            .discover_source_options(
                "notify",
                &["responder".into(), "responder".into()],
                &f.coordinator,
                &f.parent,
                &permits("caller"),
                &f.clock,
            )
            .await
            .is_err()
    );
    f.retire().await;
    let retired = f
        .registry
        .discover_source_options(
            "notify",
            &allowed,
            &f.coordinator,
            &f.parent,
            &permits("caller"),
            &f.clock,
        )
        .await
        .unwrap();
    assert_eq!(retired.len(), 0);
}

#[tokio::test]
async fn actual_approved_card_cannot_override_registry_retirement() {
    use acteon_governance::{
        control::{ControlChangeAuthorization, ControlChangeCeiling},
        registry::{AgentRegistryIssuanceCeiling, AgentRegistryQualification},
    };
    let f = Fixture::new().await;
    let qualification = AgentRegistryQualification {
        agent: f.grant.agent_resource.clone(),
        target: f.grant.target.clone(),
        revision: 1,
        bindings: std::collections::BTreeMap::from([(
            f.grant.skill.clone(),
            f.grant.binding_digest.clone(),
        )]),
    };
    let ceiling = AgentRegistryIssuanceCeiling {
        issuer: actor("operator"),
        approved: vec![qualification.clone()],
        valid_from_ms: 0,
        deadline_ms: 10_000,
    };
    f.coordinator
        .publish_agent_registry(
            "qualify-registry",
            qualification,
            0,
            &ceiling,
            &f.coordinator.snapshot().await.unwrap().stamp(),
            "reviewed registry",
            &f.clock,
        )
        .await
        .unwrap();
    let resolver = Resolver::new(&f);
    assert_eq!(f.discover(&f.parent, &resolver).await.len(), 1);
    let bounds = ControlChangeCeiling {
        actor: actor("operator"),
        subjects: vec![],
        resources: vec![f.grant.agent_resource.clone()],
        valid_from_ms: 0,
        deadline_ms: 10_000,
    };
    f.coordinator
        .change_evaluated(
            "retire-registry",
            AuthorityChange::RetireAgentRegistry {
                agent: f.grant.agent_resource.clone(),
                expected_revision: 1,
            },
            "retire reviewed epoch",
            ControlChangeAuthorization {
                ceiling: &bounds,
                evaluated_authority: &f.coordinator.snapshot().await.unwrap().stamp(),
                clock: &f.clock,
            },
        )
        .await
        .unwrap();
    assert!(f.discover(&f.parent, &resolver).await.is_empty());
    assert!(f.coordinator.snapshot().await.unwrap().starts.is_empty());
}
