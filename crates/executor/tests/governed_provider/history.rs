use super::*;

#[tokio::test]
async fn evaluated_reconciliation_staged_proof_cannot_escape_a_closure_race() {
    let faults = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
    let provider = Arc::new(Counting::new(Mode::Connection));
    let f = management_fixture(faults.clone(), provider.clone(), false, config()).await;
    let driver = f
        .driver(provider.clone(), None)
        .with_trusted_reconciliation_verifier(finality_verifier())
        .unwrap();
    driver
        .execute(&f.reference, &references(), &f.action, &actor())
        .await
        .unwrap();
    let policy = reconciliation_policy(&f).await;
    let stamp = f.coordinator.snapshot().await.unwrap().stamp();
    let proof = management_proof(&f, &driver, &policy, &stamp).await;
    let resume = faults
        .pause_next(
            KeyKind::Custom(COORDINATOR_KIND.into()),
            WriteOperation::CompareAndSwap,
            FaultTiming::Before,
        )
        .unwrap();
    let owner = actor();
    let pending = driver.reconcile_evaluated(
        &f.reference,
        &owner,
        0,
        &proof,
        reconciliation_authorization(&policy, &stamp, &f.clock),
    );
    tokio::pin!(pending);
    let closure = async {
        tokio::time::timeout(Duration::from_secs(5), async {
            while faults.consumed() == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        f.coordinator
            .change(
                "close-during-finality",
                AuthorityChange::CloseResource {
                    resource: policy.resources[0].clone(),
                },
                "police",
                "maintenance",
            )
            .await
            .unwrap();
        resume.send(()).unwrap();
    };
    let (result, ()) = tokio::join!(pending, closure);
    assert!(matches!(result, Err(GovernedProviderError::Conflict)));
    let before = f.coordinator.snapshot().await.unwrap();
    let restarted = f
        .driver(provider.clone(), None)
        .with_trusted_reconciliation_verifier(finality_verifier())
        .unwrap();
    assert!(matches!(
        restarted
            .inspect(&f.reference, &actor())
            .await
            .unwrap()
            .unwrap()
            .status,
        GovernedProviderStatus::ReconciliationRequired { .. }
    ));
    assert!(
        driver
            .reconcile(&f.reference, &actor(), &proof)
            .await
            .is_err()
    );
    let after = f.coordinator.snapshot().await.unwrap();
    assert_eq!(
        serde_json::to_value(&before).unwrap(),
        serde_json::to_value(&after).unwrap()
    );
    let fresh = after.stamp();
    assert!(matches!(
        driver
            .reconcile_evaluated(
                &f.reference,
                &actor(),
                0,
                &proof,
                reconciliation_authorization(&policy, &fresh, &f.clock)
            )
            .await
            .unwrap()
            .status,
        GovernedProviderStatus::Completed { .. }
    ));
    let state = f.coordinator.snapshot().await.unwrap();
    let root = &state.roots[&f.reference.execution_id().to_string()];
    assert_eq!((root.spent_units, root.active_attempts), (1, 0));
    assert!(state.closed_resources.contains(&policy.resources[0]));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn evaluated_reconciliation_retains_unacknowledged_original_in_one_authorized_cas() {
    let faults = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
    let provider = Arc::new(Counting::new(Mode::Connection));
    let f = management_fixture(faults.clone(), provider.clone(), false, config()).await;
    let driver = f
        .driver(provider.clone(), None)
        .with_trusted_reconciliation_verifier(finality_verifier())
        .unwrap();
    let (running, release) =
        pause_original_ack(&f, &faults, f.driver(provider.clone(), None)).await;
    let id = attempt(f.reference.execution_id(), 0);
    let before = f.coordinator.snapshot().await.unwrap();
    assert!(before.starts[&id].evidence.is_none());
    let policy = reconciliation_policy(&f).await;
    let stamp = before.stamp();
    let proof = management_proof(&f, &driver, &policy, &stamp).await;
    assert_eq!(
        serde_json::to_value(f.coordinator.snapshot().await.unwrap()).unwrap(),
        serde_json::to_value(&before).unwrap()
    );
    faults
        .fail_next(
            KeyKind::Custom(COORDINATOR_KIND.into()),
            WriteOperation::CompareAndSwap,
            FaultTiming::Before,
        )
        .unwrap();
    assert!(
        driver
            .reconcile_evaluated(
                &f.reference,
                &actor(),
                0,
                &proof,
                reconciliation_authorization(&policy, &stamp, &f.clock)
            )
            .await
            .is_err()
    );
    let failed = f.coordinator.snapshot().await.unwrap();
    assert!(failed.starts[&id].evidence.is_none());
    assert!(failed.starts[&id].reconciliation.is_none());
    assert_eq!(
        failed.roots[&f.reference.execution_id().to_string()].active_attempts,
        1
    );
    driver
        .reconcile_evaluated(
            &f.reference,
            &actor(),
            0,
            &proof,
            reconciliation_authorization(&policy, &stamp, &f.clock),
        )
        .await
        .unwrap();
    let settled = f.coordinator.snapshot().await.unwrap();
    let start = &settled.starts[&id];
    assert!(start.evidence.is_some());
    assert_eq!(
        start.reconciliation.as_ref().unwrap().original_evidence,
        start.evidence
    );
    assert_eq!(
        start.reconciliation.as_ref().unwrap().prior_status,
        acteon_governance::AttemptStatus::InFlight
    );
    assert_eq!(
        settled.roots[&f.reference.execution_id().to_string()].spent_units,
        1
    );
    assert_eq!(
        settled.roots[&f.reference.execution_id().to_string()].active_attempts,
        0
    );
    release.send(()).unwrap();
    assert!(matches!(
        running.await.unwrap().unwrap().status,
        GovernedProviderStatus::Completed { .. }
    ));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn evaluated_reconciliation_lost_settlement_ack_cannot_bypass_operator_revocation() {
    let faults = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
    let provider = Arc::new(Counting::new(Mode::Connection));
    let f = management_fixture(faults.clone(), provider.clone(), false, config()).await;
    let driver = f
        .driver(provider.clone(), None)
        .with_trusted_reconciliation_verifier(finality_verifier())
        .unwrap();
    driver
        .execute(&f.reference, &references(), &f.action, &actor())
        .await
        .unwrap();
    let policy = reconciliation_policy(&f).await;
    let stamp = f.coordinator.snapshot().await.unwrap().stamp();
    let proof = management_proof(&f, &driver, &policy, &stamp).await;
    faults
        .fail_next(
            KeyKind::Custom(COORDINATOR_KIND.into()),
            WriteOperation::CompareAndSwap,
            FaultTiming::After,
        )
        .unwrap();
    assert!(
        driver
            .reconcile_evaluated(
                &f.reference,
                &actor(),
                0,
                &proof,
                reconciliation_authorization(&policy, &stamp, &f.clock)
            )
            .await
            .is_err()
    );
    driver
        .reconcile_evaluated(
            &f.reference,
            &actor(),
            0,
            &proof,
            reconciliation_authorization(&policy, &stamp, &f.clock),
        )
        .await
        .unwrap();
    f.coordinator
        .change(
            "revoke-finality-operator",
            AuthorityChange::RevokeSubject {
                subject: "operator".into(),
            },
            "admin",
            "offboarding",
        )
        .await
        .unwrap();
    let fresh = f.coordinator.snapshot().await.unwrap().stamp();
    assert!(matches!(
        driver
            .reconcile_evaluated(
                &f.reference,
                &actor(),
                0,
                &proof,
                reconciliation_authorization(&policy, &fresh, &f.clock)
            )
            .await,
        Err(GovernedProviderError::Admission(_))
    ));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn evaluated_reconciliation_cannot_replace_a_known_result_awaiting_ack() {
    use acteon_executor::governed::reconciliation::RECONCILIATION_KIND;
    for mode in [Mode::Success, Mode::RejectFirst] {
        let faults = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
        let provider = Arc::new(Counting::new(mode));
        let mut settings = config();
        settings.max_retries = 0;
        let f = management_fixture(faults.clone(), provider.clone(), true, settings).await;
        let driver = f
            .driver(provider.clone(), None)
            .with_trusted_reconciliation_verifier(finality_verifier())
            .unwrap();
        let (running, release) =
            pause_original_ack(&f, &faults, f.driver(provider.clone(), None)).await;
        let before = f.coordinator.snapshot().await.unwrap();
        let policy = reconciliation_policy(&f).await;
        let stamp = before.stamp();
        let proof = management_proof(&f, &driver, &policy, &stamp).await;
        assert!(matches!(
            driver
                .reconcile_evaluated(
                    &f.reference,
                    &actor(),
                    0,
                    &proof,
                    reconciliation_authorization(&policy, &stamp, &f.clock)
                )
                .await,
            Err(GovernedProviderError::Conflict)
        ));
        let key = StateKey::new(
            "city",
            "tenant",
            KeyKind::Custom(RECONCILIATION_KIND.into()),
            attempt(f.reference.execution_id(), 0),
        );
        assert!(f.state.get(&key).await.unwrap().is_none());
        assert_eq!(
            serde_json::to_value(f.coordinator.snapshot().await.unwrap()).unwrap(),
            serde_json::to_value(before).unwrap()
        );
        release.send(()).unwrap();
        running.await.unwrap().unwrap();
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn evaluated_reconciliation_refuses_bad_proof_and_partial_bounds_without_staging() {
    use acteon_executor::governed::reconciliation::RECONCILIATION_KIND;
    let provider = Arc::new(Counting::new(Mode::Connection));
    let f = management_fixture(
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
    let before = f.coordinator.snapshot().await.unwrap();
    let mut policy = reconciliation_policy(&f).await;
    let stamp = before.stamp();
    let proof = management_proof(&f, &driver, &policy, &stamp).await;
    assert!(
        driver
            .reconcile_evaluated(
                &f.reference,
                &actor(),
                0,
                b"invalid-proof",
                reconciliation_authorization(&policy, &stamp, &f.clock)
            )
            .await
            .is_err()
    );
    policy.resources.pop();
    assert!(matches!(
        driver
            .reconcile_evaluated(
                &f.reference,
                &actor(),
                0,
                &proof,
                reconciliation_authorization(&policy, &stamp, &f.clock)
            )
            .await,
        Err(GovernedProviderError::Admission(_))
    ));
    let key = StateKey::new(
        "city",
        "tenant",
        KeyKind::Custom(RECONCILIATION_KIND.into()),
        attempt(f.reference.execution_id(), 0),
    );
    assert!(f.state.get(&key).await.unwrap().is_none());
    assert_coordinator_unchanged(&f, &before).await;
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn evaluated_reconciliation_lost_proof_ack_requires_fresh_authorized_acceptance() {
    use acteon_executor::governed::reconciliation::RECONCILIATION_KIND;
    let faults = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
    let provider = Arc::new(Counting::new(Mode::Connection));
    let f = management_fixture(faults.clone(), provider.clone(), false, config()).await;
    let driver = f
        .driver(provider.clone(), None)
        .with_trusted_reconciliation_verifier(finality_verifier())
        .unwrap();
    driver
        .execute(&f.reference, &references(), &f.action, &actor())
        .await
        .unwrap();
    let mut policy = reconciliation_policy(&f).await;
    let stamp = f.coordinator.snapshot().await.unwrap().stamp();
    let proof = management_proof(&f, &driver, &policy, &stamp).await;
    faults
        .fail_next(
            KeyKind::Custom(RECONCILIATION_KIND.into()),
            WriteOperation::CheckAndSet,
            FaultTiming::After,
        )
        .unwrap();
    assert!(
        driver
            .reconcile_evaluated(
                &f.reference,
                &actor(),
                0,
                &proof,
                reconciliation_authorization(&policy, &stamp, &f.clock)
            )
            .await
            .is_err()
    );
    let restarted = f
        .driver(provider.clone(), None)
        .with_trusted_reconciliation_verifier(finality_verifier())
        .unwrap();
    let staged = f.coordinator.snapshot().await.unwrap();
    assert!(matches!(
        restarted
            .inspect(&f.reference, &actor())
            .await
            .unwrap()
            .unwrap()
            .status,
        GovernedProviderStatus::ReconciliationRequired { .. }
    ));
    assert_coordinator_unchanged(&f, &staged).await;
    f.coordinator
        .change(
            "offboard-before-proof-acceptance",
            AuthorityChange::RevokeSubject {
                subject: "operator".into(),
            },
            "admin",
            "offboarding",
        )
        .await
        .unwrap();
    let fresh = f.coordinator.snapshot().await.unwrap().stamp();
    assert!(matches!(
        restarted
            .reconcile_evaluated(
                &f.reference,
                &actor(),
                0,
                &proof,
                reconciliation_authorization(&policy, &fresh, &f.clock)
            )
            .await,
        Err(GovernedProviderError::Admission(_))
    ));
    let still_pending = f.coordinator.snapshot().await.unwrap();
    assert!(
        still_pending.starts[&attempt(f.reference.execution_id(), 0)]
            .reconciliation
            .is_none()
    );
    assert_eq!(
        still_pending.roots[&f.reference.execution_id().to_string()].active_attempts,
        1
    );
    policy.actor = PrincipalIdentity::new("replacement-operator", PrincipalKind::Human).unwrap();
    restarted
        .reconcile_evaluated(
            &f.reference,
            &actor(),
            0,
            &proof,
            reconciliation_authorization(&policy, &fresh, &f.clock),
        )
        .await
        .unwrap();
    let settled = f.coordinator.snapshot().await.unwrap();
    let root = &settled.roots[&f.reference.execution_id().to_string()];
    assert_eq!((root.spent_units, root.active_attempts), (1, 0));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn evaluated_reconciliation_history_retains_acceptance_after_replay_and_restart() {
    for encrypted in [false, true] {
        let provider = Arc::new(Counting::new(Mode::Connection));
        let faults = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
        let f = management_fixture(faults.clone(), provider.clone(), false, config()).await;
        let encryptor = encrypted.then(|| {
            Arc::new(PayloadEncryptor::new(
                parse_master_key(&"02".repeat(32)).unwrap(),
            ))
        });
        let driver = f
            .driver(provider.clone(), encryptor.clone())
            .with_trusted_reconciliation_verifier(finality_verifier())
            .unwrap();
        driver
            .execute(&f.reference, &references(), &f.action, &actor())
            .await
            .unwrap();
        let mut policy = reconciliation_policy(&f).await;
        let stamp = f.coordinator.snapshot().await.unwrap().stamp();
        let proof = management_proof(&f, &driver, &policy, &stamp).await;
        faults
            .fail_next(
                KeyKind::Custom(
                    acteon_executor::governed::reconciliation::RECONCILIATION_KIND.into(),
                ),
                WriteOperation::CheckAndSet,
                FaultTiming::After,
            )
            .unwrap();
        assert!(
            driver
                .reconcile_evaluated(
                    &f.reference,
                    &actor(),
                    0,
                    &proof,
                    reconciliation_authorization(&policy, &stamp, &f.clock)
                )
                .await
                .is_err()
        );
        f.clock.advance_to(Duration::from_millis(100)).unwrap();
        driver
            .reconcile_evaluated(
                &f.reference,
                &actor(),
                0,
                &proof,
                reconciliation_authorization(&policy, &stamp, &f.clock),
            )
            .await
            .unwrap();
        f.clock.advance_to(Duration::from_millis(300)).unwrap();
        policy.actor = PrincipalIdentity::new("replacement", PrincipalKind::Human).unwrap();
        driver
            .reconcile_evaluated(
                &f.reference,
                &actor(),
                0,
                &proof,
                reconciliation_authorization(&policy, &stamp, &f.clock),
            )
            .await
            .unwrap();
        let history = f
            .history(encryptor.clone())
            .inspect(&f.reference, &actor())
            .await
            .unwrap()
            .unwrap();
        let resolution = history.attempts[0].reconciliation.as_ref().unwrap();
        let acceptance = resolution.acceptance.as_ref().unwrap();
        assert_eq!(acceptance.operator.id(), "operator");
        assert_eq!(acceptance.authority, stamp);
        assert_eq!(acceptance.accepted_at_ms, 200);
        assert_eq!(resolution.resolved_at_ms, 100);
        let wire: acteon_core::ProviderExecutionHistory =
            serde_json::from_value(serde_json::to_value(&history).unwrap()).unwrap();
        assert_eq!(
            wire.attempts[0]
                .reconciliation
                .as_ref()
                .unwrap()
                .acceptance
                .as_ref()
                .unwrap()
                .operator
                .id(),
            "operator"
        );
        let restarted = f.driver(provider.clone(), encryptor);
        let retained = restarted
            .reconciliation_record(&f.reference, &actor())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(retained.acceptance, resolution.acceptance);
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn retired_reconciliation_accepts_without_retaining_a_provider_and_survives_key_rotation() {
    for encrypted in [false, true] {
        let provider = Arc::new(Counting::new(Mode::Connection));
        let weak = Arc::downgrade(&provider);
        let f = management_fixture(
            Arc::new(MemoryStateStore::new()),
            provider.clone(),
            false,
            config(),
        )
        .await;
        let encryptor = encrypted.then(|| {
            Arc::new(PayloadEncryptor::new(
                parse_master_key(&"42".repeat(32)).unwrap(),
            ))
        });
        let digest = bound(provider.clone(), false)
            .reconciliation_binding_digest()
            .unwrap();
        let driver = f.driver(provider.clone(), encryptor.clone());
        driver
            .execute(&f.reference, &references(), &f.action, &actor())
            .await
            .unwrap();
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
        drop(driver);
        drop(provider);
        assert!(
            weak.upgrade().is_none(),
            "archive must not keep any provider alive"
        );
        let archive = retired_reconciliation_store(
            &f,
            digest.clone(),
            finality_verifier(),
            encryptor.clone(),
        );
        let policy = reconciliation_policy(&f).await;
        let stamp = f.coordinator.snapshot().await.unwrap().stamp();
        let attempt = archive
            .reconciliation_attempt_evaluated(
                &f.reference,
                &actor(),
                0,
                reconciliation_authorization(&policy, &stamp, &f.clock),
            )
            .await
            .unwrap();
        assert_eq!(attempt.binding_digest, digest);
        let proof = finality_proof(
            attempt,
            acteon_executor::governed::reconciliation::ProviderFinality::NoEffect {
                reason: "qualified retired source fenced every possible delivery".into(),
            },
        );
        archive
            .reconcile_evaluated(
                &f.reference,
                &actor(),
                0,
                &proof,
                reconciliation_authorization(&policy, &stamp, &f.clock),
            )
            .await
            .unwrap();
        let original = f.coordinator.snapshot().await.unwrap();
        drop(archive);
        let rotated = Arc::new(
            acteon_executor::governed::reconciliation::HmacFinalityVerifier::new_trusted(
                "provider-finality-v2",
                std::collections::BTreeMap::from([("replacement".into(), vec![83; 32])]),
            )
            .unwrap(),
        );
        let archive = retired_reconciliation_store(&f, digest, rotated, encryptor.clone());
        archive
            .reconcile_evaluated(
                &f.reference,
                &actor(),
                0,
                &proof,
                reconciliation_authorization(&policy, &stamp, &f.clock),
            )
            .await
            .unwrap();
        assert_coordinator_unchanged(&f, &original).await;
        let retained = f
            .history(encryptor)
            .inspect(&f.reference, &actor())
            .await
            .unwrap()
            .unwrap();
        assert!(
            retained.attempts[0]
                .reconciliation
                .as_ref()
                .unwrap()
                .acceptance
                .is_some()
        );
    }
}

#[tokio::test]
async fn retired_reconciliation_rejects_wrong_binding_owner_and_unaccepted_old_key() {
    let provider = Arc::new(Counting::new(Mode::Connection));
    let f = management_fixture(
        Arc::new(MemoryStateStore::new()),
        provider.clone(),
        false,
        config(),
    )
    .await;
    let driver = f.driver(provider.clone(), None);
    driver
        .execute(&f.reference, &references(), &f.action, &actor())
        .await
        .unwrap();
    let digest = bound(provider.clone(), false)
        .reconciliation_binding_digest()
        .unwrap();
    let policy = reconciliation_policy(&f).await;
    let stamp = f.coordinator.snapshot().await.unwrap().stamp();
    let before = f.coordinator.snapshot().await.unwrap();
    let wrong = retired_reconciliation_store(&f, "00".repeat(32), finality_verifier(), None);
    assert!(matches!(
        wrong
            .reconciliation_attempt_evaluated(
                &f.reference,
                &actor(),
                0,
                reconciliation_authorization(&policy, &stamp, &f.clock)
            )
            .await,
        Err(GovernedProviderError::Conflict)
    ));
    let archive = retired_reconciliation_store(&f, digest.clone(), finality_verifier(), None);
    let other = PrincipalIdentity::new("other", PrincipalKind::Human).unwrap();
    assert!(matches!(
        archive
            .reconciliation_attempt_evaluated(
                &f.reference,
                &other,
                0,
                reconciliation_authorization(&policy, &stamp, &f.clock)
            )
            .await,
        Err(GovernedProviderError::Ownership)
    ));
    let proof = management_proof(&f, &driver, &policy, &stamp).await;
    let rotated = Arc::new(
        acteon_executor::governed::reconciliation::HmacFinalityVerifier::new_trusted(
            "provider-finality-v2",
            std::collections::BTreeMap::from([("replacement".into(), vec![83; 32])]),
        )
        .unwrap(),
    );
    let archive = retired_reconciliation_store(&f, digest, rotated, None);
    assert!(matches!(
        archive
            .reconcile_evaluated(
                &f.reference,
                &actor(),
                0,
                &proof,
                reconciliation_authorization(&policy, &stamp, &f.clock)
            )
            .await,
        Err(GovernedProviderError::Conflict)
    ));
    assert_coordinator_unchanged(&f, &before).await;
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn retired_reconciliation_staged_receipt_requires_retained_verifier_revision() {
    use acteon_executor::governed::reconciliation::{
        HmacFinalityVerifier, ProviderFinality, sign_finality_receipt,
    };
    let faults = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
    let provider = Arc::new(Counting::new(Mode::Connection));
    let f = management_fixture(faults.clone(), provider.clone(), false, config()).await;
    f.driver(provider.clone(), None)
        .execute(&f.reference, &references(), &f.action, &actor())
        .await
        .unwrap();
    let digest = bound(provider.clone(), false)
        .reconciliation_binding_digest()
        .unwrap();
    let policy = reconciliation_policy(&f).await;
    let stamp = f.coordinator.snapshot().await.unwrap().stamp();
    let before = f.coordinator.snapshot().await.unwrap();
    let archive = retired_reconciliation_store(&f, digest.clone(), finality_verifier(), None);
    let attempt = archive
        .reconciliation_attempt_evaluated(
            &f.reference,
            &actor(),
            0,
            reconciliation_authorization(&policy, &stamp, &f.clock),
        )
        .await
        .unwrap();
    let finality = ProviderFinality::NoEffect {
        reason: "source fenced delivery".into(),
    };
    let proof = finality_proof(attempt.clone(), finality.clone());
    faults
        .fail_next(
            KeyKind::Custom(acteon_executor::governed::reconciliation::RECONCILIATION_KIND.into()),
            WriteOperation::CheckAndSet,
            FaultTiming::After,
        )
        .unwrap();
    assert!(matches!(
        archive
            .reconcile_evaluated(
                &f.reference,
                &actor(),
                0,
                &proof,
                reconciliation_authorization(&policy, &stamp, &f.clock)
            )
            .await,
        Err(GovernedProviderError::Unavailable)
    ));
    assert_coordinator_unchanged(&f, &before).await;
    drop(archive);
    let rotated = Arc::new(
        HmacFinalityVerifier::new_trusted(
            "provider-finality-v2",
            std::collections::BTreeMap::from([("replacement".into(), vec![83; 32])]),
        )
        .unwrap(),
    );
    let archive = retired_reconciliation_store(&f, digest.clone(), rotated, None);
    let replacement = sign_finality_receipt(
        attempt,
        finality,
        "provider-finality-v2",
        "replacement",
        &[83; 32],
    )
    .unwrap();
    assert!(matches!(
        archive
            .reconcile_evaluated(
                &f.reference,
                &actor(),
                0,
                &replacement,
                reconciliation_authorization(&policy, &stamp, &f.clock)
            )
            .await,
        Err(GovernedProviderError::Conflict)
    ));
    assert_coordinator_unchanged(&f, &before).await;
    drop(archive);
    retired_reconciliation_store(&f, digest, finality_verifier(), None)
        .reconcile_evaluated(
            &f.reference,
            &actor(),
            0,
            &proof,
            reconciliation_authorization(&policy, &stamp, &f.clock),
        )
        .await
        .unwrap();
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn retired_reconciliation_refuses_unsealed_legacy_work() {
    let state = Arc::new(MemoryStateStore::new());
    let provider = Arc::new(Counting::new(Mode::Connection));
    let f = management_fixture(state.clone(), provider.clone(), false, config()).await;
    f.driver(provider.clone(), None)
        .execute(&f.reference, &references(), &f.action, &actor())
        .await
        .unwrap();
    let key = StateKey::new(
        "city",
        "tenant",
        KeyKind::Custom(COORDINATOR_KIND.into()),
        "authority",
    );
    let raw = state.get(&key).await.unwrap().unwrap();
    let mut legacy: serde_json::Value = serde_json::from_str(&raw).unwrap();
    for start in legacy["starts"].as_object_mut().unwrap().values_mut() {
        start["operation_evidence"] = serde_json::Value::Null;
    }
    state
        .set(&key, &serde_json::to_string(&legacy).unwrap(), None)
        .await
        .unwrap();
    assert_eq!(
        f.history(None)
            .inspect(&f.reference, &actor())
            .await
            .unwrap()
            .unwrap()
            .operation_integrity,
        OperationIntegrity::Legacy
    );
    let policy = reconciliation_policy(&f).await;
    let stamp = f.coordinator.snapshot().await.unwrap().stamp();
    let archive = retired_reconciliation_store(
        &f,
        bound(provider.clone(), false)
            .reconciliation_binding_digest()
            .unwrap(),
        finality_verifier(),
        None,
    );
    let before = f.coordinator.snapshot().await.unwrap();
    assert!(matches!(
        archive
            .reconciliation_attempt_evaluated(
                &f.reference,
                &actor(),
                0,
                reconciliation_authorization(&policy, &stamp, &f.clock)
            )
            .await,
        Err(GovernedProviderError::Conflict)
    ));
    assert_coordinator_unchanged(&f, &before).await;
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}
#[tokio::test]
async fn reconciliation_host_freshness_loss_during_verification_prevents_proof_staging() {
    let provider = Arc::new(Counting::new(Mode::Connection));
    let f = management_fixture(
        Arc::new(MemoryStateStore::new()),
        provider.clone(),
        false,
        config(),
    )
    .await;
    let driver = f.driver(provider.clone(), None);
    driver
        .execute(&f.reference, &references(), &f.action, &actor())
        .await
        .unwrap();
    let policy = reconciliation_policy(&f).await;
    let stamp = f.coordinator.snapshot().await.unwrap().stamp();
    let proof = management_proof(&f, &driver, &policy, &stamp).await;
    let freshness = Arc::new(ReconciliationFreshness(true.into()));
    let verifier = Arc::new(SourceRevokingVerifier {
        freshness: freshness.clone(),
        qualified: finality_verifier(),
    });
    let archive = retired_reconciliation_store(
        &f,
        bound(provider.clone(), false)
            .reconciliation_binding_digest()
            .unwrap(),
        verifier,
        None,
    );
    let before = f.coordinator.snapshot().await.unwrap();
    let mut authorization = reconciliation_authorization(&policy, &stamp, &f.clock);
    authorization.guard = Some(freshness.as_ref());
    assert!(matches!(
        archive
            .reconcile_evaluated(&f.reference, &actor(), 0, &proof, authorization)
            .await,
        Err(GovernedProviderError::Admission(_))
    ));
    assert_coordinator_unchanged(&f, &before).await;
    assert_eq!(
        f.state
            .scan_keys_by_kind(KeyKind::Custom(
                acteon_executor::governed::reconciliation::RECONCILIATION_KIND.into(),
            ))
            .await
            .unwrap(),
        Vec::new(),
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}
