use super::*;

#[tokio::test]
async fn service_discovery_checks_ingress_and_private_effects_without_borrowing_permission() {
    let f = Fixture::new().await;
    let resolver = Resolver::new(&f);
    let before = serde_json::to_value(f.coordinator.snapshot().await.unwrap()).unwrap();
    f.coordinator
        .check_service_delegation_source(
            &f.parent,
            &permits("caller"),
            acteon_governance::delegation::ServiceDiscoveryBinding {
                target: &f.grant.target,
                agent_resource: &f.grant.agent_resource,
                binding_digest: &f.grant.binding_digest,
                skill: &f.grant.skill,
                ingress: &f.grant.ingress_effect,
                intent: &f.grant.effects,
                direct_effects: &f.grant.effects,
            },
            &f.clock,
        )
        .await
        .unwrap();
    let candidates = f.discover(&f.parent, &resolver).await;
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].agent_id, "responder");
    assert_eq!(candidates[0].target, actor("worker"));
    assert_eq!(candidates[0].accepted_grant, Some(reference("service")));
    assert_eq!(
        serde_json::to_value(f.coordinator.snapshot().await.unwrap()).unwrap(),
        before
    );
    assert!(
        f.coordinator
            .register_permitted_attempt(PermittedAttempt {
                id: "cannot-borrow",
                context: &f.parent,
                permits: &permits("caller"),
                effect: &provider(),
                request_digest: f.parent.reference().unwrap().request_digest(),
                units: 1,
                clock: &f.clock
            })
            .await
            .is_err()
    );
    // Actual new input requires a separately authenticated recipient admission.
    let mut recipient = admission(&f.coordinator, "worker", vec![provider()]).await;
    recipient.binding.request_digest = "e".repeat(64);
    let child = f
        .contexts
        .capture_delegated_child(DelegatedContextAdmission {
            admission_key: "selected-service",
            parent: &f.parent,
            parent_permits: &permits("caller"),
            grant: candidates[0].accepted_grant.clone().unwrap(),
            binding_digest: &candidates[0].binding_digest,
            recipient,
            recipient_permits: &permits("worker"),
            credential: credential("worker"),
            representation: None,
            intent_effects: vec![provider()],
            onward_grants: vec![],
            limits: limits(),
            clock: &f.clock,
        })
        .await
        .unwrap();
    assert_ne!(child.execution_id(), f.recipient.execution_id());
    let start = f
        .coordinator
        .register_permitted_attempt(PermittedAttempt {
            id: "private-effect",
            context: &child,
            permits: &permits("worker"),
            effect: &provider(),
            request_digest: child.reference().unwrap().request_digest(),
            units: 1,
            clock: &f.clock,
        })
        .await
        .unwrap();
    assert!(matches!(
        start,
        acteon_governance::StartRegistration::New(_)
    ));
    let state = f.coordinator.snapshot().await.unwrap();
    assert_eq!(
        state.roots[&f.parent.execution_id().to_string()].spent_units,
        1
    );
    assert_eq!(
        state.roots[&child.execution_id().to_string()].spent_units,
        1
    );
    assert_eq!(
        state.roots[&f.recipient.execution_id().to_string()].spent_units,
        0
    );
}

#[tokio::test]
async fn peer_authorization_is_opaque_durable_and_delivered_once() {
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
    pause_remote_for_authorization(&f, &transport, &adapter, accepted.submission_id).await;
    adapter.outcome.store(30, Ordering::SeqCst);
    let parent_permits = permits("caller");
    let authorize = || {
        transport.resolve_authorization(
            &f.registry,
            "responder",
            "notify",
            &f.parent,
            &parent_permits,
            PeerAuthorizationInput {
                submission_id: accepted.submission_id,
                challenge_id: "authorization-approval",
            },
        )
    };
    let resolved = authorize().await.unwrap();
    assert!(matches!(
        resolved.status,
        PeerAuthorizationStatus::Resolved { ref task, ref progress_cursor }
            if task.status.state == TaskState::Working && progress_cursor == "\"cursor-3\""
    ));
    let replay = authorize().await.unwrap();
    assert_eq!(replay.authorization_id, resolved.authorization_id);
    assert!(matches!(
        replay.status,
        PeerAuthorizationStatus::Resolved { .. }
    ));
    assert_eq!(adapter.authorization_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn peer_authorization_reconciles_lost_response_without_verifier_replay() {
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
    pause_remote_for_authorization(&f, &transport, &adapter, accepted.submission_id).await;
    adapter.outcome.store(31, Ordering::SeqCst);
    let input = PeerAuthorizationInput {
        submission_id: accepted.submission_id,
        challenge_id: "authorization-approval",
    };
    let uncertain = transport
        .resolve_authorization(
            &f.registry,
            "responder",
            "notify",
            &f.parent,
            &permits("caller"),
            input,
        )
        .await
        .unwrap();
    assert!(matches!(
        uncertain.status,
        PeerAuthorizationStatus::Uncertain
    ));
    let recovered = transport
        .resolve_authorization(
            &f.registry,
            "responder",
            "notify",
            &f.parent,
            &permits("caller"),
            PeerAuthorizationInput {
                submission_id: accepted.submission_id,
                challenge_id: "authorization-approval",
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        recovered.status,
        PeerAuthorizationStatus::Resolved { ref task, .. }
            if task.status.state == TaskState::Working
    ));
    assert_eq!(adapter.authorization_calls.load(Ordering::SeqCst), 1);
    assert_eq!(adapter.observation_calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn peer_authorization_does_not_treat_ambiguous_cancellation_as_resolution() {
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
    pause_remote_for_authorization(&f, &transport, &adapter, accepted.submission_id).await;
    adapter.outcome.store(34, Ordering::SeqCst);
    let input = PeerAuthorizationInput {
        submission_id: accepted.submission_id,
        challenge_id: "authorization-approval",
    };
    let first = transport
        .resolve_authorization(
            &f.registry,
            "responder",
            "notify",
            &f.parent,
            &permits("caller"),
            input,
        )
        .await
        .unwrap();
    assert!(matches!(first.status, PeerAuthorizationStatus::Uncertain));

    let replay = transport
        .resolve_authorization(
            &f.registry,
            "responder",
            "notify",
            &f.parent,
            &permits("caller"),
            PeerAuthorizationInput {
                submission_id: accepted.submission_id,
                challenge_id: "authorization-approval",
            },
        )
        .await
        .unwrap();
    assert!(matches!(replay.status, PeerAuthorizationStatus::Uncertain));
    assert_eq!(adapter.authorization_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn peer_authorization_rejects_a_success_response_without_safe_task_progress() {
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
    pause_remote_for_authorization(&f, &transport, &adapter, accepted.submission_id).await;
    adapter.outcome.store(33, Ordering::SeqCst);
    let receipt = transport
        .resolve_authorization(
            &f.registry,
            "responder",
            "notify",
            &f.parent,
            &permits("caller"),
            PeerAuthorizationInput {
                submission_id: accepted.submission_id,
                challenge_id: "authorization-approval",
            },
        )
        .await
        .unwrap();
    assert!(matches!(receipt.status, PeerAuthorizationStatus::Uncertain));
    assert_eq!(adapter.authorization_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn peer_authorization_denial_is_durable_and_revocation_blocks_delivery() {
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
    pause_remote_for_authorization(&f, &transport, &adapter, accepted.submission_id).await;
    adapter.outcome.store(32, Ordering::SeqCst);
    for _ in 0..2 {
        let denied = transport
            .resolve_authorization(
                &f.registry,
                "responder",
                "notify",
                &f.parent,
                &permits("caller"),
                PeerAuthorizationInput {
                    submission_id: accepted.submission_id,
                    challenge_id: "authorization-approval",
                },
            )
            .await
            .unwrap();
        assert!(matches!(
            denied.status,
            PeerAuthorizationStatus::Rejected { ref code }
                if code == "authorization_revoked"
        ));
    }
    assert_eq!(adapter.authorization_calls.load(Ordering::SeqCst), 1);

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
    pause_remote_for_authorization(&f, &transport, &adapter, accepted.submission_id).await;
    f.retire().await;
    assert!(matches!(
        transport
            .resolve_authorization(
                &f.registry,
                "responder",
                "notify",
                &f.parent,
                &permits("caller"),
                PeerAuthorizationInput {
                    submission_id: accepted.submission_id,
                    challenge_id: "authorization-approval",
                },
            )
            .await,
        Err(PeerTransportError::Refused)
    ));
    assert_eq!(adapter.authorization_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn peer_input_continuation_is_pinned_delivered_once_and_replayable() {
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
    pause_remote_for_input(&f, &transport, &adapter, accepted.submission_id).await;
    adapter.outcome.store(20, Ordering::SeqCst);
    let response = TaskMessage::text("input-response", TaskRole::User, "service is payments");
    let continued = transport
        .continue_task(
            &f.registry,
            "responder",
            "notify",
            &f.parent,
            &permits("caller"),
            PeerContinuationInput {
                submission_id: accepted.submission_id,
                response: &response,
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        continued.status,
        PeerContinuationStatus::Accepted { ref task, ref progress_cursor }
            if task.status.state == TaskState::Working
                && progress_cursor == "\"cursor-3\""
                && task.history.iter().any(|message| {
                    message.message_id == "input-response"
                        && message.task_id.as_deref() == Some("remote-task")
                        && message.metadata
                            .get(acteon_core::TASK_CHALLENGE_ID_METADATA_KEY)
                            .and_then(serde_json::Value::as_str)
                            == Some("input-approval")
                })
    ));
    let replay = transport
        .continue_task(
            &f.registry,
            "responder",
            "notify",
            &f.parent,
            &permits("caller"),
            PeerContinuationInput {
                submission_id: accepted.submission_id,
                response: &response,
            },
        )
        .await
        .unwrap();
    assert_eq!(replay.continuation_id, continued.continuation_id);
    assert!(matches!(
        replay.status,
        PeerContinuationStatus::Accepted { .. }
    ));
    assert_eq!(adapter.continuation_calls.load(Ordering::SeqCst), 1);
    corrupt_continuation_prior_task(&f, replay.continuation_id).await;
    assert!(matches!(
        transport
            .continue_task(
                &f.registry,
                "responder",
                "notify",
                &f.parent,
                &permits("caller"),
                PeerContinuationInput {
                    submission_id: accepted.submission_id,
                    response: &response,
                },
            )
            .await,
        Err(PeerTransportError::Conflict)
    ));
}

#[tokio::test]
async fn peer_input_continuation_preserves_ambiguity_and_rejects_caller_authority() {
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
    pause_remote_for_input(&f, &transport, &adapter, accepted.submission_id).await;
    let mut injected = TaskMessage::text("input-response", TaskRole::User, "payments");
    injected.task_id = Some("remote-task".into());
    assert!(matches!(
        transport
            .continue_task(
                &f.registry,
                "responder",
                "notify",
                &f.parent,
                &permits("caller"),
                PeerContinuationInput {
                    submission_id: accepted.submission_id,
                    response: &injected,
                },
            )
            .await,
        Err(PeerTransportError::Invalid)
    ));
    adapter.outcome.store(21, Ordering::SeqCst);
    let response = TaskMessage::text("input-response", TaskRole::User, "payments");
    for _ in 0..2 {
        let receipt = transport
            .continue_task(
                &f.registry,
                "responder",
                "notify",
                &f.parent,
                &permits("caller"),
                PeerContinuationInput {
                    submission_id: accepted.submission_id,
                    response: &response,
                },
            )
            .await
            .unwrap();
        assert!(matches!(receipt.status, PeerContinuationStatus::Uncertain));
    }
    assert!(matches!(
        transport
            .continue_task(
                &f.registry,
                "responder",
                "notify",
                &f.parent,
                &permits("caller"),
                PeerContinuationInput {
                    submission_id: accepted.submission_id,
                    response: &TaskMessage::text("different-response", TaskRole::User, "orders",),
                },
            )
            .await,
        Err(PeerTransportError::Conflict)
    ));
    assert_eq!(adapter.continuation_calls.load(Ordering::SeqCst), 1);
    f.retire().await;
    assert!(matches!(
        transport
            .continue_task(
                &f.registry,
                "responder",
                "notify",
                &f.parent,
                &permits("caller"),
                PeerContinuationInput {
                    submission_id: accepted.submission_id,
                    response: &response,
                },
            )
            .await,
        Err(PeerTransportError::Refused)
    ));
    assert_eq!(adapter.continuation_calls.load(Ordering::SeqCst), 1);
}
