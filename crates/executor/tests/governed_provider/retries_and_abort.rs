use super::*;

#[tokio::test]
async fn required_credential_profile_refuses_actor_only_contexts() {
    let provider = Arc::new(Counting::new(Mode::Success));
    let f = fixture(
        Arc::new(MemoryStateStore::new()),
        provider.clone(),
        false,
        config(),
    )
    .await;
    let driver = f
        .driver(provider.clone(), None)
        .require_credential_authority();
    assert!(matches!(
        driver
            .execute(&f.reference, &references(), &f.action, &actor())
            .await,
        Err(GovernedProviderError::Admission(
            "CREDENTIAL_AUTHORITY_REQUIRED"
        ))
    ));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    assert!(f.coordinator.snapshot().await.unwrap().starts.is_empty());
    assert!(
        f.state
            .get(&key(
                &f,
                OPERATION_KIND,
                f.reference.execution_id().to_string()
            ))
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn an_accepted_root_cannot_adopt_a_new_binding_or_failure_contract() {
    use acteon_executor::catalog::QualifiedProviderCatalog;
    for change_failure_contract in [false, true] {
        let provider = Arc::new(Counting::new(Mode::Success));
        let f = fixture(
            Arc::new(MemoryStateStore::new()),
            provider.clone(),
            false,
            config(),
        )
        .await;
        let selected: Arc<dyn DynProvider> = provider.clone();
        let changed = if change_failure_contract {
            bound(selected.clone(), false)
                .with_failure_contract(Arc::new(KnownRateLimit))
                .unwrap()
        } else {
            let new_binding = BoundProvider::new_trusted(
                selected.clone(),
                &endpoint(),
                "work",
                "definition-v2",
                vec![],
            )
            .unwrap();
            let catalog = QualifiedProviderCatalog::new_trusted(vec![new_binding]).unwrap();
            catalog.resolve(&f.action, &selected).unwrap().clone()
        };
        assert_ne!(changed.effect(), bound(selected, false).effect());
        let driver = GovernedProviderExecutor::new(
            f.state.clone(),
            f.coordinator.clone(),
            f.contexts.clone(),
            changed,
            f.settings.clone(),
            f.clock.clone(),
            None,
        )
        .unwrap();
        assert!(matches!(
            driver
                .execute(&f.reference, &references(), &f.action, &actor())
                .await,
            Err(GovernedProviderError::Admission("ATTEMPT_DENIED"))
        ));
        assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
        let snapshot = f.coordinator.snapshot().await.unwrap();
        let root = &snapshot.roots[&f.reference.execution_id().to_string()];
        assert_eq!(root.spent_units, 0);
        assert_eq!(root.active_attempts, 0);
    }
}

#[tokio::test]
async fn strict_mediator_requires_authority_exact_instance_actor_and_credential() {
    let provider = Arc::new(Counting::new(Mode::Success));
    let selected: Arc<dyn DynProvider> = provider.clone();
    let mut f = fixture(
        Arc::new(MemoryStateStore::new()),
        selected.clone(),
        false,
        config(),
    )
    .await;
    let mediator = GovernedProviderMediator::new(vec![f.driver(selected.clone(), None)]).unwrap();
    assert_eq!(
        mediation_code(mediated(&mediator, &f.action, &selected, None).await),
        "EXECUTION_AUTHORITY_REQUIRED"
    );
    // Even a signed actor-only context cannot enter the credential profile.
    let actor_only =
        ProviderExecutionAuthority::new_trusted(f.reference.clone(), actor(), references());
    assert_eq!(
        mediation_code(mediated(&mediator, &f.action, &selected, Some(&actor_only)).await),
        "GOVERNED_EXECUTION_REFUSED"
    );
    bind_credential(&mut f, selected.clone()).await;
    let authority =
        ProviderExecutionAuthority::new_trusted(f.reference.clone(), actor(), references());
    let substitute: Arc<dyn DynProvider> = Arc::new(Counting::new(Mode::Success));
    assert_eq!(
        mediation_code(mediated(&mediator, &f.action, &substitute, Some(&authority)).await),
        "PROVIDER_UNQUALIFIED"
    );
    let wrong_actor = ProviderExecutionAuthority::new_trusted(
        f.reference.clone(),
        PrincipalIdentity::new("other", PrincipalKind::Agent).unwrap(),
        references(),
    );
    assert_eq!(
        mediation_code(mediated(&mediator, &f.action, &selected, Some(&wrong_actor)).await),
        "GOVERNED_EXECUTION_REFUSED"
    );
    let mut altered = f.action.clone();
    altered.payload = serde_json::json!({"different":"work"});
    assert_eq!(
        mediation_code(mediated(&mediator, &altered, &selected, Some(&authority)).await),
        "GOVERNED_EXECUTION_REFUSED"
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        mediation_code(
            mediator
                .execute(ProviderInvocation {
                    action: &f.action,
                    selected: &selected,
                    authority: Some(&authority),
                    context: Some(&acteon_provider::DispatchContext::default()),
                    origin: ProviderInvocationOrigin::Dispatch,
                })
                .await
        ),
        "GOVERNED_CONTEXT_UNSUPPORTED"
    );
    for _ in 0..2 {
        assert!(matches!(
            mediated(&mediator, &f.action, &selected, Some(&authority)).await,
            ActionOutcome::Executed(_)
        ));
    }
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn strict_mediator_preserves_uncertain_work_without_automatic_resend() {
    let provider = Arc::new(Counting::new(Mode::Connection));
    let selected: Arc<dyn DynProvider> = provider.clone();
    let mut f = fixture(
        Arc::new(MemoryStateStore::new()),
        selected.clone(),
        false,
        config(),
    )
    .await;
    bind_credential(&mut f, selected.clone()).await;
    let authority =
        ProviderExecutionAuthority::new_trusted(f.reference.clone(), actor(), references());
    let mediator = GovernedProviderMediator::new(vec![f.driver(selected.clone(), None)]).unwrap();
    for _ in 0..2 {
        let outcome = mediated(&mediator, &f.action, &selected, Some(&authority)).await;
        let ActionOutcome::ProviderPending(work) = outcome else {
            panic!("uncertain work must remain pending")
        };
        assert_eq!(work.execution_id, f.reference.execution_id());
        assert_eq!(work.attempts, 1);
        assert!(matches!(
            work.state,
            acteon_core::ProviderWorkState::ReconciliationRequired { .. }
        ));
    }
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    let snapshot = f.coordinator.snapshot().await.unwrap();
    let root = &snapshot.roots[&f.reference.execution_id().to_string()];
    assert_eq!(root.active_attempts, 1);
    assert_eq!(root.spent_units, 1);
}

#[tokio::test]
async fn strict_mediator_rejects_ambiguous_routes() {
    let provider: Arc<dyn DynProvider> = Arc::new(Counting::new(Mode::Success));
    let f = fixture(
        Arc::new(MemoryStateStore::new()),
        provider.clone(),
        false,
        config(),
    )
    .await;
    assert!(GovernedProviderMediator::new(vec![]).is_err());
    assert!(
        GovernedProviderMediator::new(vec![
            f.driver(provider.clone(), None),
            f.driver(provider, None)
        ])
        .is_err()
    );
}

#[tokio::test]
async fn strict_mediator_observes_current_revocation_before_any_attempt() {
    let provider = Arc::new(Counting::new(Mode::Success));
    let selected: Arc<dyn DynProvider> = provider.clone();
    let mut f = fixture(
        Arc::new(MemoryStateStore::new()),
        selected.clone(),
        false,
        config(),
    )
    .await;
    bind_credential(&mut f, selected.clone()).await;
    let authority =
        ProviderExecutionAuthority::new_trusted(f.reference.clone(), actor(), references());
    let mediator = GovernedProviderMediator::new(vec![f.driver(selected.clone(), None)]).unwrap();
    f.coordinator
        .change(
            "stop-credential",
            AuthorityChange::RevokeCredential {
                credential_id: "key".into(),
                expected_revision: 1,
            },
            "issuer",
            "offboarding",
        )
        .await
        .unwrap();
    assert_eq!(
        mediation_code(mediated(&mediator, &f.action, &selected, Some(&authority)).await),
        "GOVERNED_EXECUTION_REFUSED"
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    let snapshot = f.coordinator.snapshot().await.unwrap();
    assert!(snapshot.starts.is_empty());
    assert_eq!(
        snapshot.roots[&f.reference.execution_id().to_string()].spent_units,
        0
    );
}

#[tokio::test]
async fn provider_abort_requires_restriction_and_settles_only_with_qualified_finality() {
    let provider = Arc::new(Counting::new(Mode::Block));
    let aborter = Arc::new(AbortAdapter::new(AbortMode::Finality));
    let f = Arc::new(
        fixture(
            Arc::new(MemoryStateStore::new()),
            provider.clone(),
            false,
            config(),
        )
        .await,
    );
    let driver = Arc::new(
        f.driver(provider.clone(), None)
            .with_trusted_reconciliation_verifier(finality_verifier())
            .unwrap()
            .with_trusted_abort_adapter(aborter.clone())
            .unwrap(),
    );
    let running = {
        let f = f.clone();
        let driver = driver.clone();
        tokio::spawn(async move {
            driver
                .execute(&f.reference, &references(), &f.action, &actor())
                .await
        })
    };
    tokio::time::timeout(Duration::from_secs(5), provider.entered.notified())
        .await
        .unwrap();

    assert!(matches!(
        driver.abort_restricted(&f.reference, &actor()).await,
        Err(GovernedProviderError::Admission(_))
    ));
    assert_eq!(aborter.calls.load(Ordering::SeqCst), 0);
    f.coordinator
        .change(
            "cancel-for-provider-abort",
            AuthorityChange::CancelExecution {
                execution_id: f.reference.execution_id().to_string(),
            },
            "host",
            "stop and request provider abort",
        )
        .await
        .unwrap();

    let receipt = driver
        .abort_restricted(&f.reference, &actor())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        receipt.abort,
        ProviderAbortStatus::Reconciled { .. }
    ));
    let GovernedProviderStatus::Completed {
        outcome: ActionOutcome::Failed(error),
    } = receipt.execution.status
    else {
        panic!("qualified no-effect finality must settle the attempt")
    };
    assert_eq!(error.code, "RECONCILED_NO_EFFECT");
    assert_eq!(aborter.calls.load(Ordering::SeqCst), 1);

    assert!(matches!(
        driver
            .abort_restricted(&f.reference, &actor())
            .await
            .unwrap()
            .unwrap()
            .abort,
        ProviderAbortStatus::Reconciled { .. }
    ));
    assert_eq!(aborter.calls.load(Ordering::SeqCst), 1);
    provider.release.add_permits(1);
    let late = running.await.unwrap().unwrap();
    assert!(matches!(
        late.status,
        GovernedProviderStatus::Completed {
            outcome: ActionOutcome::Failed(_)
        }
    ));
}

#[tokio::test]
async fn provider_abort_replays_retained_proof_without_resending_after_restart() {
    let provider = Arc::new(Counting::new(Mode::Block));
    let aborter = Arc::new(AbortAdapter::new(AbortMode::Finality));
    let f = Arc::new(
        fixture(
            Arc::new(MemoryStateStore::new()),
            provider.clone(),
            false,
            config(),
        )
        .await,
    );
    let driver = Arc::new(
        f.driver(provider.clone(), None)
            .with_trusted_abort_adapter(aborter.clone())
            .unwrap(),
    );
    let running = {
        let f = f.clone();
        let driver = driver.clone();
        tokio::spawn(async move {
            driver
                .execute(&f.reference, &references(), &f.action, &actor())
                .await
        })
    };
    tokio::time::timeout(Duration::from_secs(5), provider.entered.notified())
        .await
        .unwrap();
    f.coordinator
        .change(
            "cancel-before-retained-abort-proof",
            AuthorityChange::CancelExecution {
                execution_id: f.reference.execution_id().to_string(),
            },
            "host",
            "stop and retain provider abort finality",
        )
        .await
        .unwrap();

    assert!(matches!(
        driver.abort_restricted(&f.reference, &actor()).await,
        Err(GovernedProviderError::Admission(_))
    ));
    assert_eq!(aborter.calls.load(Ordering::SeqCst), 1);

    let restarted = f
        .driver(provider.clone(), None)
        .with_trusted_reconciliation_verifier(finality_verifier())
        .unwrap();
    assert!(matches!(
        restarted
            .abort_restricted(&f.reference, &actor())
            .await
            .unwrap()
            .unwrap()
            .abort,
        ProviderAbortStatus::Reconciled { .. }
    ));
    assert_eq!(aborter.calls.load(Ordering::SeqCst), 1);
    provider.release.add_permits(1);
    assert!(matches!(
        running.await.unwrap().unwrap().status,
        GovernedProviderStatus::Completed {
            outcome: ActionOutcome::Failed(_)
        }
    ));
}

#[tokio::test]
async fn provider_abort_crash_is_uncertain_and_never_automatically_resent() {
    let provider = Arc::new(Counting::new(Mode::Block));
    let aborter = Arc::new(AbortAdapter::new(AbortMode::Block));
    let f = Arc::new(
        fixture(
            Arc::new(MemoryStateStore::new()),
            provider.clone(),
            false,
            config(),
        )
        .await,
    );
    let driver = Arc::new(
        f.driver(provider.clone(), None)
            .with_trusted_reconciliation_verifier(finality_verifier())
            .unwrap()
            .with_trusted_abort_adapter(aborter.clone())
            .unwrap(),
    );
    let running = {
        let f = f.clone();
        let driver = driver.clone();
        tokio::spawn(async move {
            driver
                .execute(&f.reference, &references(), &f.action, &actor())
                .await
        })
    };
    tokio::time::timeout(Duration::from_secs(5), provider.entered.notified())
        .await
        .unwrap();
    f.coordinator
        .change(
            "cancel-before-lost-abort-response",
            AuthorityChange::CancelExecution {
                execution_id: f.reference.execution_id().to_string(),
            },
            "host",
            "stop and request provider abort",
        )
        .await
        .unwrap();
    let delivery = {
        let f = f.clone();
        let driver = driver.clone();
        tokio::spawn(async move { driver.abort_restricted(&f.reference, &actor()).await })
    };
    tokio::time::timeout(Duration::from_secs(5), aborter.entered.notified())
        .await
        .unwrap();
    delivery.abort();
    assert!(delivery.await.unwrap_err().is_cancelled());

    let restarted = f
        .driver(provider.clone(), None)
        .with_trusted_reconciliation_verifier(finality_verifier())
        .unwrap();
    let receipt = restarted
        .abort_restricted(&f.reference, &actor())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        receipt.abort,
        ProviderAbortStatus::Uncertain { .. }
    ));
    assert_eq!(aborter.calls.load(Ordering::SeqCst), 1);
    provider.release.add_permits(1);
    completed(&running.await.unwrap().unwrap().status);
}

#[tokio::test]
async fn provider_abort_timeout_is_uncertain_and_never_automatically_resent() {
    let provider = Arc::new(Counting::new(Mode::Connection));
    let aborter = Arc::new(AbortAdapter::new(AbortMode::Block));
    let mut settings = config();
    settings.execution_timeout = Duration::from_millis(20);
    let f = fixture(
        Arc::new(MemoryStateStore::new()),
        provider.clone(),
        false,
        settings,
    )
    .await;
    let driver = f
        .driver(provider, None)
        .with_trusted_abort_adapter(aborter.clone())
        .unwrap();
    assert!(matches!(
        driver
            .execute(&f.reference, &references(), &f.action, &actor())
            .await
            .unwrap()
            .status,
        GovernedProviderStatus::ReconciliationRequired { .. }
    ));
    f.coordinator
        .change(
            "cancel-before-abort-timeout",
            AuthorityChange::CancelExecution {
                execution_id: f.reference.execution_id().to_string(),
            },
            "host",
            "bound provider abort delivery",
        )
        .await
        .unwrap();

    let receipt = driver
        .abort_restricted(&f.reference, &actor())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        receipt.abort,
        ProviderAbortStatus::Uncertain { .. }
    ));
    assert_eq!(aborter.calls.load(Ordering::SeqCst), 1);
    assert!(matches!(
        driver
            .abort_restricted(&f.reference, &actor())
            .await
            .unwrap()
            .unwrap()
            .abort,
        ProviderAbortStatus::Uncertain { .. }
    ));
    assert_eq!(aborter.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn unsupported_provider_abort_reports_restriction_without_claiming_cancellation() {
    let provider = Arc::new(Counting::new(Mode::Block));
    let aborter = Arc::new(AbortAdapter::new(AbortMode::Unsupported));
    let f = Arc::new(
        fixture(
            Arc::new(MemoryStateStore::new()),
            provider.clone(),
            false,
            config(),
        )
        .await,
    );
    let driver = Arc::new(
        f.driver(provider.clone(), None)
            .with_trusted_abort_adapter(aborter.clone())
            .unwrap(),
    );
    let running = {
        let f = f.clone();
        let driver = driver.clone();
        tokio::spawn(async move {
            driver
                .execute(&f.reference, &references(), &f.action, &actor())
                .await
        })
    };
    tokio::time::timeout(Duration::from_secs(5), provider.entered.notified())
        .await
        .unwrap();
    f.coordinator
        .change(
            "cancel-unsupported-provider-abort",
            AuthorityChange::CancelExecution {
                execution_id: f.reference.execution_id().to_string(),
            },
            "host",
            "stop without provider abort capability",
        )
        .await
        .unwrap();
    let receipt = driver
        .abort_restricted(&f.reference, &actor())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(receipt.abort, ProviderAbortStatus::RestrictedOnly);
    assert_eq!(aborter.calls.load(Ordering::SeqCst), 1);
    assert!(matches!(
        receipt.execution.status,
        GovernedProviderStatus::InFlight { .. }
    ));
    let replay = driver
        .abort_restricted(&f.reference, &actor())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(replay.abort, ProviderAbortStatus::RestrictedOnly);
    assert_eq!(aborter.calls.load(Ordering::SeqCst), 1);
    provider.release.add_permits(1);
    completed(&running.await.unwrap().unwrap().status);
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // One ordered recovery and accounting scenario.
async fn reconciliation_preserves_uncertainty_and_recovers_after_cancellation_and_expiry() {
    use acteon_executor::governed::reconciliation::ProviderFinality;
    let provider = Arc::new(Counting::new(Mode::Connection));
    let f = fixture(
        Arc::new(MemoryStateStore::new()),
        provider.clone(),
        false,
        config(),
    )
    .await;
    let driver = f
        .driver(provider.clone(), None)
        .with_trusted_reconciliation_verifier(finality_verifier())
        .unwrap();
    assert!(matches!(
        driver
            .execute(&f.reference, &references(), &f.action, &actor())
            .await
            .unwrap()
            .status,
        GovernedProviderStatus::ReconciliationRequired { .. }
    ));
    let original = f.coordinator.snapshot().await.unwrap();
    let id = attempt(f.reference.execution_id(), 0);
    let original_ref = original.starts[&id].evidence.clone().unwrap();
    let original_key = StateKey::new(
        "city",
        "tenant",
        KeyKind::Custom(RESULT_KIND.into()),
        id.clone(),
    );
    let original_bytes = f.state.get(&original_key).await.unwrap().unwrap();
    let pending = driver
        .reconciliation_attempt(&f.reference, &actor())
        .await
        .unwrap()
        .unwrap();
    f.coordinator
        .change(
            "cancel",
            AuthorityChange::CancelExecution {
                execution_id: f.reference.execution_id().to_string(),
            },
            "host",
            "stop execution",
        )
        .await
        .unwrap();
    f.clock.advance_to(Duration::from_secs(20)).unwrap();
    let proof = finality_proof(
        pending,
        ProviderFinality::Completed {
            response: ProviderResponse::success(
                serde_json::json!({"external_receipt":"committed"}),
            ),
        },
    );
    completed(
        &driver
            .reconcile(&f.reference, &actor(), &proof)
            .await
            .unwrap()
            .status,
    );
    completed(
        &driver
            .reconcile(&f.reference, &actor(), &proof)
            .await
            .unwrap()
            .status,
    );
    let restarted = f.driver(provider.clone(), None); // no current verifier needed for pinned evidence
    completed(
        &restarted
            .inspect(&f.reference, &actor())
            .await
            .unwrap()
            .unwrap()
            .status,
    );
    completed(
        &restarted
            .execute(&f.reference, &references(), &f.action, &actor())
            .await
            .unwrap()
            .status,
    );
    let snapshot = f.coordinator.snapshot().await.unwrap();
    let start = &snapshot.starts[&id];
    assert_eq!(start.evidence, Some(original_ref.clone()));
    assert_eq!(
        start.reconciliation.as_ref().unwrap().original_evidence,
        Some(original_ref)
    );
    assert_eq!(
        f.state.get(&original_key).await.unwrap().unwrap(),
        original_bytes
    );
    assert_eq!(
        (
            snapshot.roots[&f.reference.execution_id().to_string()].spent_units,
            snapshot.roots[&f.reference.execution_id().to_string()].active_attempts
        ),
        (1, 0)
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn reconciliation_no_effect_is_terminal_and_not_an_automatic_retry_permit() {
    use acteon_executor::governed::reconciliation::ProviderFinality;
    let provider = Arc::new(Counting::new(Mode::Connection));
    let f = fixture(
        Arc::new(MemoryStateStore::new()),
        provider.clone(),
        false,
        config(),
    )
    .await;
    let driver = f
        .driver(provider.clone(), None)
        .with_trusted_reconciliation_verifier(finality_verifier())
        .unwrap();
    driver
        .execute(&f.reference, &references(), &f.action, &actor())
        .await
        .unwrap();
    let pending = driver
        .reconciliation_attempt(&f.reference, &actor())
        .await
        .unwrap()
        .unwrap();
    let proof = finality_proof(
        pending.clone(),
        ProviderFinality::NoEffect {
            reason: "provider fenced the attempt without an effect".into(),
        },
    );
    let receipt = driver
        .reconcile(&f.reference, &actor(), &proof)
        .await
        .unwrap();
    let GovernedProviderStatus::Completed {
        outcome: ActionOutcome::Failed(error),
    } = receipt.status
    else {
        panic!("no effect should be a terminal failure")
    };
    assert_eq!(error.code, "RECONCILED_NO_EFFECT");
    assert!(!error.retryable);
    assert_eq!(error.attempts, 1);
    assert_eq!(
        driver
            .execute(&f.reference, &references(), &f.action, &actor())
            .await
            .unwrap()
            .attempts,
        1
    );
    let conflicting = finality_proof(
        pending,
        ProviderFinality::Completed {
            response: ProviderResponse::success(serde_json::json!({"different":true})),
        },
    );
    assert!(
        driver
            .reconcile(&f.reference, &actor(), &conflicting)
            .await
            .is_err()
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        f.coordinator.snapshot().await.unwrap().roots[&f.reference.execution_id().to_string()]
            .active_attempts,
        0
    );
}

#[tokio::test]
async fn reconciliation_refuses_wrong_signature_attempt_binding_and_oversized_claims() {
    use acteon_executor::governed::reconciliation::{ProviderFinality, sign_finality_receipt};
    let provider = Arc::new(Counting::new(Mode::Connection));
    let f = fixture(
        Arc::new(MemoryStateStore::new()),
        provider.clone(),
        false,
        config(),
    )
    .await;
    let driver = f
        .driver(provider.clone(), None)
        .with_trusted_reconciliation_verifier(finality_verifier())
        .unwrap();
    driver
        .execute(&f.reference, &references(), &f.action, &actor())
        .await
        .unwrap();
    let pending = driver
        .reconciliation_attempt(&f.reference, &actor())
        .await
        .unwrap()
        .unwrap();
    let result = || ProviderFinality::Completed {
        response: ProviderResponse::success(serde_json::json!({"done":true})),
    };
    let mut wrong_attempt = pending.clone();
    wrong_attempt.token = uuid::Uuid::new_v4().to_string();
    let mut wrong_input = pending.clone();
    wrong_input.binding_digest = "f".repeat(64);
    let mut wrong_action = pending.clone();
    wrong_action.action_id = uuid::Uuid::new_v4().to_string();
    let proof = finality_proof(pending.clone(), result());
    let mut tampered: serde_json::Value = serde_json::from_slice(&proof).unwrap();
    tampered["finality"]["response"]["body"] = serde_json::json!({"forged":true});
    for proof in [
        sign_finality_receipt(
            pending,
            result(),
            "provider-finality-v1",
            "issuer-key",
            &[48; 32],
        )
        .unwrap(),
        finality_proof(wrong_attempt, result()),
        finality_proof(wrong_input, result()),
        finality_proof(wrong_action, result()),
        serde_json::to_vec(&tampered).unwrap(),
        vec![b'x'; 64 * 1024 + 1],
        b"model said completed".to_vec(),
    ] {
        assert!(
            driver
                .reconcile(&f.reference, &actor(), &proof)
                .await
                .is_err()
        );
    }
    let snapshot = f.coordinator.snapshot().await.unwrap();
    assert_eq!(
        snapshot.roots[&f.reference.execution_id().to_string()].active_attempts,
        1
    );
    assert!(snapshot.starts.values().all(|s| s.reconciliation.is_none()));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn reconciliation_repairs_proof_and_settlement_ack_loss_without_resending() {
    use acteon_executor::governed::reconciliation::{ProviderFinality, RECONCILIATION_KIND};
    for kind in [RECONCILIATION_KIND, COORDINATOR_KIND] {
        let faults = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
        let provider = Arc::new(Counting::new(Mode::Connection));
        let f = fixture(faults.clone(), provider.clone(), false, config()).await;
        let driver = f
            .driver(provider.clone(), None)
            .with_trusted_reconciliation_verifier(finality_verifier())
            .unwrap();
        driver
            .execute(&f.reference, &references(), &f.action, &actor())
            .await
            .unwrap();
        let pending = driver
            .reconciliation_attempt(&f.reference, &actor())
            .await
            .unwrap()
            .unwrap();
        let proof = finality_proof(
            pending,
            ProviderFinality::Completed {
                response: ProviderResponse::success(serde_json::json!({"done":true})),
            },
        );
        faults
            .fail_next(
                KeyKind::Custom(kind.into()),
                if kind == RECONCILIATION_KIND {
                    WriteOperation::CheckAndSet
                } else {
                    WriteOperation::CompareAndSwap
                },
                FaultTiming::After,
            )
            .unwrap();
        assert!(
            driver
                .reconcile(&f.reference, &actor(), &proof)
                .await
                .is_err()
        );
        let bare = f.driver(provider.clone(), None);
        if kind == RECONCILIATION_KIND {
            assert!(matches!(
                bare.inspect(&f.reference, &actor())
                    .await
                    .unwrap()
                    .unwrap()
                    .status,
                GovernedProviderStatus::ReconciliationRequired { .. }
            ));
            assert_eq!(
                f.coordinator.snapshot().await.unwrap().roots
                    [&f.reference.execution_id().to_string()]
                    .active_attempts,
                1
            );
        }
        let restarted = f
            .driver(provider.clone(), None)
            .with_trusted_reconciliation_verifier(finality_verifier())
            .unwrap();
        completed(
            &restarted
                .inspect(&f.reference, &actor())
                .await
                .unwrap()
                .unwrap()
                .status,
        );
        completed(
            &restarted
                .reconcile(&f.reference, &actor(), &proof)
                .await
                .unwrap()
                .status,
        );
        assert_eq!(
            f.coordinator.snapshot().await.unwrap().roots[&f.reference.execution_id().to_string()]
                .active_attempts,
            0
        );
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    }
}
