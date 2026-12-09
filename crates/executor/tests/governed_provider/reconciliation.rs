use super::*;

#[tokio::test]
async fn reconciliation_reverifies_unpinned_evidence_and_digest_pins_accepted_history() {
    use acteon_executor::governed::reconciliation::{ProviderFinality, RECONCILIATION_KIND};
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
    let key = StateKey::new(
        "city",
        "tenant",
        KeyKind::Custom(RECONCILIATION_KIND.into()),
        pending.attempt_id.clone(),
    );
    let proof = finality_proof(
        pending,
        ProviderFinality::Completed {
            response: ProviderResponse::success(serde_json::json!({"done":true})),
        },
    );
    faults
        .fail_next(
            KeyKind::Custom(RECONCILIATION_KIND.into()),
            WriteOperation::CheckAndSet,
            FaultTiming::After,
        )
        .unwrap();
    assert!(
        driver
            .reconcile(&f.reference, &actor(), &proof)
            .await
            .is_err()
    );
    let original = f.state.get(&key).await.unwrap().unwrap();
    let mut tampered: serde_json::Value = serde_json::from_str(&original).unwrap();
    tampered["outcome"]["Executed"]["body"] = serde_json::json!({"forged":true});
    f.state
        .set(&key, &serde_json::to_string(&tampered).unwrap(), None)
        .await
        .unwrap();
    assert!(driver.inspect(&f.reference, &actor()).await.is_err());
    assert_eq!(
        f.coordinator.snapshot().await.unwrap().roots[&f.reference.execution_id().to_string()]
            .active_attempts,
        1
    );
    f.state.set(&key, &original, None).await.unwrap();
    completed(
        &driver
            .inspect(&f.reference, &actor())
            .await
            .unwrap()
            .unwrap()
            .status,
    );
    f.state
        .set(&key, &serde_json::to_string(&tampered).unwrap(), None)
        .await
        .unwrap();
    assert!(
        f.driver(provider.clone(), None)
            .inspect(&f.reference, &actor())
            .await
            .is_err()
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn reconciliation_of_inflight_work_fences_late_worker_settlement_without_reopening() {
    use acteon_executor::governed::reconciliation::ProviderFinality;
    let provider = Arc::new(Counting::new(Mode::Block));
    let f = Arc::new(
        fixture(
            Arc::new(MemoryStateStore::new()),
            provider.clone(),
            false,
            config(),
        )
        .await,
    );
    let running_f = f.clone();
    let running_provider = provider.clone();
    let running = tokio::spawn(async move {
        running_f
            .driver(running_provider, None)
            .execute(
                &running_f.reference,
                &references(),
                &running_f.action,
                &actor(),
            )
            .await
    });
    provider.entered.notified().await;
    let driver = f
        .driver(provider.clone(), None)
        .with_trusted_reconciliation_verifier(finality_verifier())
        .unwrap();
    let pending = driver
        .reconciliation_attempt(&f.reference, &actor())
        .await
        .unwrap()
        .unwrap();
    let proof = finality_proof(
        pending,
        ProviderFinality::Completed {
            response: ProviderResponse::success(serde_json::json!({"external_finality":true})),
        },
    );
    completed(
        &driver
            .reconcile(&f.reference, &actor(), &proof)
            .await
            .unwrap()
            .status,
    );
    provider.release.add_permits(1);
    completed(&running.await.unwrap().unwrap().status);
    let snapshot = f.coordinator.snapshot().await.unwrap();
    let start = snapshot.starts.values().next().unwrap();
    assert!(start.evidence.is_none());
    assert!(
        start
            .reconciliation
            .as_ref()
            .unwrap()
            .original_evidence
            .is_none()
    );
    assert_eq!(
        snapshot.roots[&f.reference.execution_id().to_string()].active_attempts,
        0
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn reconciliation_of_abandoned_registration_requires_finality_and_never_sends() {
    use acteon_executor::governed::reconciliation::ProviderFinality;
    let faults = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
    let provider = Arc::new(Counting::new(Mode::Success));
    let f = fixture(faults.clone(), provider.clone(), false, config()).await;
    faults
        .fail_next(
            KeyKind::Custom(COORDINATOR_KIND.into()),
            WriteOperation::CompareAndSwap,
            FaultTiming::After,
        )
        .unwrap();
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
        GovernedProviderStatus::InFlight { .. }
    ));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    let pending = driver
        .reconciliation_attempt(&f.reference, &actor())
        .await
        .unwrap()
        .unwrap();
    // The external issuer attests a permanent no-effect tombstone, not an empty
    // lookup or an elapsed lease. Lost acknowledgement alone is insufficient.
    let proof = finality_proof(
        pending,
        ProviderFinality::NoEffect {
            reason: "external attempt tombstone is irrevocable".into(),
        },
    );
    assert!(
        driver
            .reconcile(
                &f.reference,
                &PrincipalIdentity::new("other", PrincipalKind::Agent).unwrap(),
                &proof
            )
            .await
            .is_err()
    );
    assert!(
        f.driver(provider.clone(), None)
            .reconcile(&f.reference, &actor(), &proof)
            .await
            .is_err()
    );
    assert_eq!(
        f.coordinator.snapshot().await.unwrap().roots[&f.reference.execution_id().to_string()]
            .active_attempts,
        1
    );
    let receipt = driver
        .reconcile(&f.reference, &actor(), &proof)
        .await
        .unwrap();
    assert!(matches!(
        receipt.status,
        GovernedProviderStatus::Completed {
            outcome: ActionOutcome::Failed(_)
        }
    ));
    let record = driver
        .reconciliation_record(&f.reference, &actor())
        .await
        .unwrap()
        .unwrap();
    assert!(record.original_evidence.is_none());
    assert_eq!(record.verifier_revision, "provider-finality-v1");
    assert_eq!(record.proof_digest.len(), 64);
    assert!(matches!(
        f.driver(provider.clone(), None)
            .execute(&f.reference, &references(), &f.action, &actor())
            .await
            .unwrap()
            .status,
        GovernedProviderStatus::Completed {
            outcome: ActionOutcome::Failed(_)
        }
    ));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn reconciliation_candidate_cannot_replace_a_known_result_awaiting_ledger_ack() {
    use acteon_executor::governed::reconciliation::{ProviderFinality, RECONCILIATION_KIND};
    let faults = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
    let provider = Arc::new(Counting::new(Mode::Block));
    let f = Arc::new(fixture(faults.clone(), provider.clone(), false, config()).await);
    let work = f.clone();
    let selected = provider.clone();
    let running = tokio::spawn(async move {
        work.driver(selected, None)
            .execute(&work.reference, &references(), &work.action, &actor())
            .await
    });
    provider.entered.notified().await;
    let observer = f
        .driver(provider.clone(), None)
        .with_trusted_reconciliation_verifier(finality_verifier())
        .unwrap();
    let pending = observer
        .reconciliation_attempt(&f.reference, &actor())
        .await
        .unwrap()
        .unwrap();
    let proof = finality_proof(
        pending,
        ProviderFinality::Completed {
            response: ProviderResponse::success(serde_json::json!({"external_receipt":true})),
        },
    );
    faults
        .fail_next(
            KeyKind::Custom(RECONCILIATION_KIND.into()),
            WriteOperation::CheckAndSet,
            FaultTiming::After,
        )
        .unwrap();
    assert!(
        observer
            .reconcile(&f.reference, &actor(), &proof)
            .await
            .is_err()
    );
    let consumed = faults.consumed();
    let release = faults
        .pause_next(
            KeyKind::Custom(COORDINATOR_KIND.into()),
            WriteOperation::CompareAndSwap,
            FaultTiming::Before,
        )
        .unwrap();
    provider.release.add_permits(1);
    tokio::time::timeout(Duration::from_secs(5), async {
        while faults.consumed() == consumed {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let receipt = observer
        .inspect(&f.reference, &actor())
        .await
        .unwrap()
        .unwrap();
    let GovernedProviderStatus::Completed {
        outcome: ActionOutcome::Executed(response),
    } = receipt.status
    else {
        panic!("ordinary receipt must win")
    };
    assert_eq!(response.body["secret"], "receipt-secret");
    assert!(
        observer
            .reconciliation_record(&f.reference, &actor())
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        observer
            .reconcile(&f.reference, &actor(), &proof)
            .await
            .is_err()
    );
    release.send(()).unwrap();
    completed(&running.await.unwrap().unwrap().status);
    assert_eq!(
        f.coordinator.snapshot().await.unwrap().roots[&f.reference.execution_id().to_string()]
            .active_attempts,
        0
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn original_operation_seal_detects_delivery_identity_tampering_in_plain_and_encrypted_state()
{
    for encrypted in [false, true] {
        let provider = Arc::new(Counting::new(Mode::Success));
        let f = fixture(
            Arc::new(MemoryStateStore::new()),
            provider.clone(),
            false,
            config(),
        )
        .await;
        let encryptor = encrypted.then(|| {
            Arc::new(PayloadEncryptor::new(
                parse_master_key(&"01".repeat(32)).unwrap(),
            ))
        });
        let driver = f.driver(provider.clone(), encryptor.clone());
        completed(
            &driver
                .execute(&f.reference, &references(), &f.action, &actor())
                .await
                .unwrap()
                .status,
        );
        let operation_key = key(&f, OPERATION_KIND, f.reference.execution_id().to_string());
        let original = f.state.get(&operation_key).await.unwrap().unwrap();
        let raw = encryptor
            .as_ref()
            .map_or_else(|| original.clone(), |e| e.decrypt_str(&original).unwrap());
        let mut value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        value["action"]["id"] = serde_json::json!(uuid::Uuid::new_v4().to_string());
        let changed: Action = serde_json::from_value(value["action"].clone()).unwrap();
        assert_eq!(
            governed_provider_input_digest(&changed).unwrap(),
            f.reference.request_digest()
        );
        let changed = serde_json::to_string(&value).unwrap();
        let encoded = encryptor
            .as_ref()
            .map_or_else(|| changed.clone(), |e| e.encrypt_str(&changed).unwrap());
        f.state.set(&operation_key, &encoded, None).await.unwrap();
        assert!(matches!(
            driver.inspect(&f.reference, &actor()).await,
            Err(GovernedProviderError::Conflict)
        ));
        assert!(matches!(
            driver
                .execute(&f.reference, &references(), &f.action, &actor())
                .await,
            Err(GovernedProviderError::Conflict)
        ));
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
        f.state.set(&operation_key, &original, None).await.unwrap();
        completed(
            &driver
                .inspect(&f.reference, &actor())
                .await
                .unwrap()
                .unwrap()
                .status,
        );
    }
}

#[tokio::test]
async fn history_survives_changed_retry_configuration_stop_and_expiry_with_encrypted_records() {
    for encrypted in [false, true] {
        let provider = Arc::new(Counting::new(Mode::Success));
        let mut f = fixture(
            Arc::new(MemoryStateStore::new()),
            provider.clone(),
            false,
            config(),
        )
        .await;
        let encryptor = encrypted.then(|| {
            Arc::new(PayloadEncryptor::new(
                parse_master_key(&"01".repeat(32)).unwrap(),
            ))
        });
        let driver = f.driver(provider.clone(), encryptor.clone());
        completed(
            &driver
                .execute(&f.reference, &references(), &f.action, &actor())
                .await
                .unwrap()
                .status,
        );
        drop(driver);
        f.settings.max_retries = 0;
        assert!(matches!(
            f.driver(provider.clone(), encryptor.clone())
                .inspect(&f.reference, &actor())
                .await,
            Err(GovernedProviderError::Conflict)
        ));
        f.coordinator
            .change(
                "cancel",
                AuthorityChange::CancelExecution {
                    execution_id: f.reference.execution_id().to_string(),
                },
                "host",
                "retire execution",
            )
            .await
            .unwrap();
        f.clock.advance_to(Duration::from_secs(20)).unwrap();
        let before = serde_json::to_value(f.coordinator.snapshot().await.unwrap()).unwrap();
        let archive = f.history(encryptor);
        let receipt = archive
            .inspect_execution(f.reference.execution_id(), &actor())
            .await
            .unwrap()
            .unwrap();
        assert_public_history_wire(&receipt);
        completed(&receipt.receipt.status);
        assert!(receipt.cancellation_fenced);
        assert_eq!(receipt.operation_integrity, OperationIntegrity::Sealed);
        assert_eq!(receipt.metadata.unwrap().max_attempts, 3);
        assert_eq!(receipt.attempts.len(), 1);
        assert_eq!(
            before,
            serde_json::to_value(f.coordinator.snapshot().await.unwrap()).unwrap()
        );
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn history_preserves_unresolved_evidence_and_charges_without_a_provider_or_verifier() {
    let provider = Arc::new(Counting::new(Mode::Connection));
    let f = fixture(
        Arc::new(MemoryStateStore::new()),
        provider.clone(),
        false,
        config(),
    )
    .await;
    f.driver(provider.clone(), None)
        .execute(&f.reference, &references(), &f.action, &actor())
        .await
        .unwrap();
    let before = f.coordinator.snapshot().await.unwrap();
    let receipt = f
        .history(None)
        .inspect(&f.reference, &actor())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        receipt.receipt.status,
        GovernedProviderStatus::ReconciliationRequired { .. }
    ));
    assert_eq!(
        receipt.attempts[0].original_evidence,
        before.starts[&attempt(f.reference.execution_id(), 0)].evidence
    );
    assert!(receipt.attempts[0].original_outcome.is_some());
    assert!(receipt.attempts[0].reconciliation.is_none());
    assert_eq!(
        serde_json::to_value(&before).unwrap(),
        serde_json::to_value(f.coordinator.snapshot().await.unwrap()).unwrap()
    );
    let root = &before.roots[&f.reference.execution_id().to_string()];
    assert_eq!((root.spent_units, root.active_attempts), (1, 1));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn history_does_not_adopt_an_uncommitted_finality_proof_or_repair_state() {
    use acteon_executor::governed::reconciliation::{ProviderFinality, RECONCILIATION_KIND};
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
            KeyKind::Custom(RECONCILIATION_KIND.into()),
            WriteOperation::CheckAndSet,
            FaultTiming::After,
        )
        .unwrap();
    assert!(
        driver
            .reconcile(&f.reference, &actor(), &proof)
            .await
            .is_err()
    );
    let before = serde_json::to_value(f.coordinator.snapshot().await.unwrap()).unwrap();
    let consumed = faults.consumed();
    faults
        .fail_next(
            KeyKind::Custom(COORDINATOR_KIND.into()),
            WriteOperation::CompareAndSwap,
            FaultTiming::Before,
        )
        .unwrap();
    for _ in 0..2 {
        let receipt = f
            .history(None)
            .inspect(&f.reference, &actor())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            receipt.receipt.status,
            GovernedProviderStatus::ReconciliationRequired { .. }
        ));
        assert!(receipt.attempts[0].reconciliation.is_none());
    }
    assert_eq!(faults.consumed(), consumed);
    assert_eq!(
        before,
        serde_json::to_value(f.coordinator.snapshot().await.unwrap()).unwrap()
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn history_reads_pinned_finality_and_refuses_missing_or_corrupt_attestations() {
    use acteon_executor::governed::reconciliation::{ProviderFinality, RECONCILIATION_KIND};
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
        pending,
        ProviderFinality::Completed {
            response: ProviderResponse::success(serde_json::json!({"external_receipt":"done"})),
        },
    );
    completed(
        &driver
            .reconcile(&f.reference, &actor(), &proof)
            .await
            .unwrap()
            .status,
    );
    drop(driver);
    let archive = f.history(None);
    let receipt = archive
        .inspect(&f.reference, &actor())
        .await
        .unwrap()
        .unwrap();
    assert_public_history_wire(&receipt);
    completed(&receipt.receipt.status);
    assert!(receipt.attempts[0].original_evidence.is_some());
    assert!(receipt.attempts[0].original_outcome.is_some());
    assert_eq!(
        receipt.attempts[0]
            .reconciliation
            .as_ref()
            .unwrap()
            .prior_status,
        acteon_governance::AttemptStatus::Uncertain
    );
    let storage = key(
        &f,
        RECONCILIATION_KIND,
        attempt(f.reference.execution_id(), 0),
    );
    let original = f.state.get(&storage).await.unwrap().unwrap();
    f.state.delete(&storage).await.unwrap();
    assert!(matches!(
        archive.inspect(&f.reference, &actor()).await,
        Err(GovernedProviderError::Unavailable)
    ));
    f.state
        .set(&storage, &format!("{original} "), None)
        .await
        .unwrap();
    assert!(matches!(
        archive.inspect(&f.reference, &actor()).await,
        Err(GovernedProviderError::Conflict)
    ));
    f.state.set(&storage, &original, None).await.unwrap();
    completed(
        &archive
            .inspect(&f.reference, &actor())
            .await
            .unwrap()
            .unwrap()
            .receipt
            .status,
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn legacy_history_does_not_invent_metadata_seals_or_hide_attempts_using_mutated_settings() {
    let provider = Arc::new(Counting::new(Mode::RejectFirst));
    let f = fixture(
        Arc::new(MemoryStateStore::new()),
        provider.clone(),
        true,
        config(),
    )
    .await;
    completed(
        &f.driver(provider.clone(), None)
            .execute(&f.reference, &references(), &f.action, &actor())
            .await
            .unwrap()
            .status,
    );
    let storage = key(&f, COORDINATOR_KIND, "authority".into());
    let mut state: serde_json::Value =
        serde_json::from_str(&f.state.get(&storage).await.unwrap().unwrap()).unwrap();
    // Emulate retained pre-seal rows using the optional wire-field compatibility.
    for row in state["starts"].as_object_mut().unwrap().values_mut() {
        row.as_object_mut().unwrap().remove("operation_evidence");
    }
    f.state
        .set(&storage, &state.to_string(), None)
        .await
        .unwrap();
    let operation_key = key(&f, OPERATION_KIND, f.reference.execution_id().to_string());
    let mut op: serde_json::Value =
        serde_json::from_str(&f.state.get(&operation_key).await.unwrap().unwrap()).unwrap();
    op["action"]["id"] = serde_json::json!(uuid::Uuid::new_v4().to_string());
    op["settings"]["max_attempts"] = serde_json::json!(1);
    op["settings"]["delays_ns"] = serde_json::json!([]);
    f.state
        .set(&operation_key, &op.to_string(), None)
        .await
        .unwrap();
    let before = serde_json::to_value(f.coordinator.snapshot().await.unwrap()).unwrap();
    let receipt = f
        .history(None)
        .inspect(&f.reference, &actor())
        .await
        .unwrap()
        .unwrap();
    assert_public_history_wire(&receipt);
    completed(&receipt.receipt.status);
    assert_eq!(receipt.operation_integrity, OperationIntegrity::Legacy);
    assert!(receipt.metadata.is_none());
    assert_eq!(receipt.binding.unwrap().provider_revision, "definition-v1");
    assert_eq!(receipt.receipt.attempts, 2);
    assert_eq!(receipt.attempts.len(), 2);
    assert_eq!(
        before,
        serde_json::to_value(f.coordinator.snapshot().await.unwrap()).unwrap()
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn history_requires_the_authenticated_owner_scope_signed_context_and_original_operation() {
    let provider = Arc::new(Counting::new(Mode::Success));
    let f = fixture(
        Arc::new(MemoryStateStore::new()),
        provider.clone(),
        false,
        config(),
    )
    .await;
    completed(
        &f.driver(provider.clone(), None)
            .execute(&f.reference, &references(), &f.action, &actor())
            .await
            .unwrap()
            .status,
    );
    let archive = f.history(None);
    let foreign = PrincipalIdentity::new("other", PrincipalKind::Agent).unwrap();
    assert!(matches!(
        archive.inspect(&f.reference, &foreign).await,
        Err(GovernedProviderError::Ownership)
    ));
    assert!(matches!(
        archive
            .inspect_execution(f.reference.execution_id(), &foreign)
            .await,
        Err(GovernedProviderError::Ownership)
    ));
    assert!(
        archive
            .inspect_execution(uuid::Uuid::new_v4(), &actor())
            .await
            .unwrap()
            .is_none()
    );
    let other = AuthorityCoordinator::initialize(
        f.state.clone(),
        "other-scope",
        "tenant",
        CoordinatorLimits::default(),
    )
    .await
    .unwrap();
    let wrong_scope =
        HistoricalProviderStore::new(f.state.clone(), other, f.contexts.clone(), None);
    assert!(matches!(
        wrong_scope.inspect(&f.reference, &actor()).await,
        Err(GovernedProviderError::Ownership)
    ));
    let operation_key = key(&f, OPERATION_KIND, f.reference.execution_id().to_string());
    let original = f.state.get(&operation_key).await.unwrap().unwrap();
    let mut op: serde_json::Value = serde_json::from_str(&original).unwrap();
    op["action"]["id"] = serde_json::json!(uuid::Uuid::new_v4().to_string());
    f.state
        .set(&operation_key, &op.to_string(), None)
        .await
        .unwrap();
    assert!(matches!(
        archive.inspect(&f.reference, &actor()).await,
        Err(GovernedProviderError::Conflict)
    ));
    f.state.set(&operation_key, &original, None).await.unwrap();
    let context_key = key(
        &f,
        acteon_governance::context::CONTEXT_KIND,
        f.reference.context_id().to_string(),
    );
    f.state.delete(&context_key).await.unwrap();
    assert!(matches!(
        archive.inspect(&f.reference, &actor()).await,
        Err(GovernedProviderError::Unavailable)
    ));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn history_does_not_promote_a_known_result_before_ledger_acknowledgement() {
    let faults = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
    let provider = Arc::new(Counting::new(Mode::Block));
    let f = Arc::new(fixture(faults.clone(), provider.clone(), false, config()).await);
    let task = {
        let f = f.clone();
        let provider = provider.clone();
        tokio::spawn(async move {
            f.driver(provider, None)
                .execute(&f.reference, &references(), &f.action, &actor())
                .await
        })
    };
    tokio::time::timeout(Duration::from_secs(5), provider.entered.notified())
        .await
        .unwrap();
    let consumed = faults.consumed();
    let release = faults
        .pause_next(
            KeyKind::Custom(COORDINATOR_KIND.into()),
            WriteOperation::CompareAndSwap,
            FaultTiming::Before,
        )
        .unwrap();
    provider.release.add_permits(1);
    tokio::time::timeout(Duration::from_secs(5), async {
        while faults.consumed() == consumed {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(
        f.state
            .get(&key(
                &f,
                RESULT_KIND,
                attempt(f.reference.execution_id(), 0)
            ))
            .await
            .unwrap()
            .is_some()
    );
    let before = serde_json::to_value(f.coordinator.snapshot().await.unwrap()).unwrap();
    let receipt = f
        .history(None)
        .inspect(&f.reference, &actor())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        receipt.receipt.status,
        GovernedProviderStatus::InFlight { .. }
    ));
    assert!(receipt.attempts[0].original_outcome.is_none());
    assert!(receipt.attempts[0].original_evidence.is_none());
    assert_eq!(
        before,
        serde_json::to_value(f.coordinator.snapshot().await.unwrap()).unwrap()
    );
    release.send(()).unwrap();
    completed(
        &tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .status,
    );
    completed(
        &f.history(None)
            .inspect(&f.reference, &actor())
            .await
            .unwrap()
            .unwrap()
            .receipt
            .status,
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn history_reports_prepared_work_without_inventing_a_delivery_identity() {
    let faults = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
    let provider = Arc::new(Counting::new(Mode::Success));
    let f = fixture(faults.clone(), provider.clone(), false, config()).await;
    faults
        .fail_next(
            KeyKind::Custom(COORDINATOR_KIND.into()),
            WriteOperation::CompareAndSwap,
            FaultTiming::Before,
        )
        .unwrap();
    assert!(
        f.driver(provider.clone(), None)
            .execute(&f.reference, &references(), &f.action, &actor())
            .await
            .is_err()
    );
    let receipt = f
        .history(None)
        .inspect(&f.reference, &actor())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        receipt.receipt.status,
        GovernedProviderStatus::Prepared
    ));
    assert_public_history_wire(&receipt);
    assert_eq!(receipt.operation_integrity, OperationIntegrity::Unstarted);
    assert!(receipt.metadata.is_none());
    assert!(receipt.binding.is_none());
    assert!(receipt.attempts.is_empty());
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        f.coordinator.snapshot().await.unwrap().roots[&f.reference.execution_id().to_string()]
            .spent_units,
        0
    );
}

#[tokio::test]
async fn history_refuses_missing_original_operation_and_digest_pinned_result() {
    let provider = Arc::new(Counting::new(Mode::Success));
    let f = fixture(
        Arc::new(MemoryStateStore::new()),
        provider.clone(),
        false,
        config(),
    )
    .await;
    completed(
        &f.driver(provider.clone(), None)
            .execute(&f.reference, &references(), &f.action, &actor())
            .await
            .unwrap()
            .status,
    );
    let archive = f.history(None);
    let operation_key = key(&f, OPERATION_KIND, f.reference.execution_id().to_string());
    let original = f.state.get(&operation_key).await.unwrap().unwrap();
    f.state.delete(&operation_key).await.unwrap();
    assert!(matches!(
        archive.inspect(&f.reference, &actor()).await,
        Err(GovernedProviderError::Unavailable)
    ));
    f.state.set(&operation_key, &original, None).await.unwrap();
    let output_key = key(&f, RESULT_KIND, attempt(f.reference.execution_id(), 0));
    let evidence = f.state.get(&output_key).await.unwrap().unwrap();
    f.state.delete(&output_key).await.unwrap();
    assert!(matches!(
        archive.inspect(&f.reference, &actor()).await,
        Err(GovernedProviderError::Unavailable)
    ));
    f.state
        .set(&output_key, &format!("{evidence} "), None)
        .await
        .unwrap();
    assert!(matches!(
        archive.inspect(&f.reference, &actor()).await,
        Err(GovernedProviderError::Conflict)
    ));
    f.state.set(&output_key, &evidence, None).await.unwrap();
    completed(
        &archive
            .inspect(&f.reference, &actor())
            .await
            .unwrap()
            .unwrap()
            .receipt
            .status,
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}
