use super::*;

#[tokio::test]
async fn signed_federated_input_executes_once_through_the_governed_provider_boundary() {
    let provider = Arc::new(Counting::new(Mode::Success));
    let mut f = management_fixture(
        Arc::new(MemoryStateStore::new()),
        provider.clone(),
        false,
        config(),
    )
    .await;
    let signer = FederationEnvelopeSigner::from_secret([9; 32]);
    let (invocation, trust) = federated_invocation(&mut f, &signer).await;
    let driver = f.driver(provider.clone(), None);

    let first = driver
        .execute_federated(&invocation, &f.action, &actor())
        .await
        .unwrap();
    completed(&first.status);
    assert_eq!(first.attempts, 1);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);

    let replay = driver
        .execute_federated(&invocation, &f.action, &actor())
        .await
        .unwrap();
    completed(&replay.status);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    let start = f
        .coordinator
        .snapshot()
        .await
        .unwrap()
        .starts
        .get(&invocation.attempt_id(0).unwrap())
        .unwrap()
        .clone();
    assert!(start.operation_evidence.is_some());
    assert_eq!(
        start.request_digest,
        governed_provider_input_digest(&f.action).unwrap()
    );

    let ceiling = FederationTrustIssuanceCeiling {
        issuer: PrincipalIdentity::new("federation-admin", PrincipalKind::Human).unwrap(),
        approved: vec![trust],
        valid_from_ms: 0,
        deadline_ms: 10_000,
    };
    f.coordinator
        .revoke_federation_trust_evaluated(
            "revoke-partner-key",
            "partner-key-2026",
            1,
            &ceiling,
            &f.coordinator.snapshot().await.unwrap().stamp(),
            "partner trust revoked",
            f.clock.as_ref(),
        )
        .await
        .unwrap();
    let after_revocation = driver
        .execute_federated(&invocation, &f.action, &actor())
        .await
        .unwrap();
    completed(&after_revocation.status);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    let history = f
        .history(None)
        .inspect_execution(first.execution_id, &actor())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(history.operation_integrity, OperationIntegrity::Sealed);
    assert_eq!(
        history.attempts[0].attempt_id,
        invocation.attempt_id(0).unwrap()
    );
}

#[tokio::test]
async fn federated_input_mismatch_and_invalid_signature_never_reach_the_provider() {
    let provider = Arc::new(Counting::new(Mode::Success));
    let mut f = management_fixture(
        Arc::new(MemoryStateStore::new()),
        provider.clone(),
        false,
        config(),
    )
    .await;
    let signer = FederationEnvelopeSigner::from_secret([8; 32]);
    let (invocation, _) = federated_invocation(&mut f, &signer).await;
    let driver = f.driver(provider.clone(), None);
    let mut changed = f.action.clone();
    changed.payload = serde_json::json!({"value":"unsigned replacement"});
    assert!(matches!(
        driver
            .execute_federated(&invocation, &changed, &actor())
            .await,
        Err(GovernedProviderError::Ownership)
    ));

    let mut forged = invocation.clone();
    forged.signature.replace_range(0..2, "00");
    assert!(matches!(
        driver.execute_federated(&forged, &f.action, &actor()).await,
        Err(GovernedProviderError::Admission(_))
    ));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn federated_known_rejection_retries_with_distinct_budgeted_attempts() {
    let provider = Arc::new(Counting::new(Mode::RejectFirst));
    let mut f = management_fixture(
        Arc::new(MemoryStateStore::new()),
        provider.clone(),
        true,
        config(),
    )
    .await;
    let signer = FederationEnvelopeSigner::from_secret([7; 32]);
    let (invocation, _) = federated_invocation(&mut f, &signer).await;
    let receipt = f
        .driver(provider.clone(), None)
        .execute_federated(&invocation, &f.action, &actor())
        .await
        .unwrap();
    completed(&receipt.status);
    assert_eq!(receipt.attempts, 2);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    let snapshot = f.coordinator.snapshot().await.unwrap();
    assert!(
        snapshot
            .starts
            .contains_key(&invocation.attempt_id(0).unwrap())
    );
    assert!(
        snapshot
            .starts
            .contains_key(&invocation.attempt_id(1).unwrap())
    );
    let root = snapshot
        .federation_imports
        .values()
        .next()
        .and_then(|imported| snapshot.roots.get(&imported.root_id))
        .unwrap();
    assert_eq!(root.spent_units, 2);
}
#[tokio::test]
async fn replacement_replays_original_result_and_action_without_a_second_send() {
    let provider = Arc::new(Counting::new(Mode::Success));
    let f = fixture(
        Arc::new(MemoryStateStore::new()),
        provider.clone(),
        false,
        config(),
    )
    .await;
    let result = f
        .driver(provider.clone(), None)
        .execute(&f.reference, &references(), &f.action, &actor())
        .await
        .unwrap();
    completed(&result.status);
    let mut delivery = f.action.clone();
    delivery.id = acteon_core::ActionId::new(uuid::Uuid::new_v4().to_string());
    delivery.created_at = chrono::Utc::now();
    completed(
        &f.driver(provider.clone(), None)
            .execute(&f.reference, &references(), &delivery, &actor())
            .await
            .unwrap()
            .status,
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    assert_eq!(*provider.ids.lock().unwrap(), vec![f.action.id.to_string()]);
    let state = f.coordinator.snapshot().await.unwrap();
    let start = &state.starts[&attempt(f.reference.execution_id(), 0)];
    assert!(start.evidence.is_some());
    assert_eq!(
        state.roots[&f.reference.execution_id().to_string()].active_attempts,
        0
    );
}
#[tokio::test]
async fn concurrent_workers_compete_for_one_stable_attempt() {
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
    let first = {
        let f = f.clone();
        let provider = provider.clone();
        tokio::spawn(async move {
            f.driver(provider, None)
                .execute(&f.reference, &references(), &f.action, &actor())
                .await
        })
    };
    provider.entered.notified().await;
    let second = f
        .driver(provider.clone(), None)
        .execute(&f.reference, &references(), &f.action, &actor())
        .await
        .unwrap();
    assert!(matches!(
        second.status,
        GovernedProviderStatus::InFlight { .. }
    ));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    provider.release.add_permits(1);
    completed(&first.await.unwrap().unwrap().status);
}
#[tokio::test]
async fn ambiguous_error_and_cancelled_future_retain_capacity_without_replay() {
    for mode in [Mode::Connection, Mode::Block] {
        let provider = Arc::new(Counting::new(mode));
        let f = Arc::new(
            fixture(
                Arc::new(MemoryStateStore::new()),
                provider.clone(),
                false,
                config(),
            )
            .await,
        );
        if matches!(mode, Mode::Block) {
            let task = {
                let f = f.clone();
                let provider = provider.clone();
                tokio::spawn(async move {
                    f.driver(provider, None)
                        .execute(&f.reference, &references(), &f.action, &actor())
                        .await
                })
            };
            provider.entered.notified().await;
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
        } else {
            assert!(matches!(
                f.driver(provider.clone(), None)
                    .execute(&f.reference, &references(), &f.action, &actor())
                    .await
                    .unwrap()
                    .status,
                GovernedProviderStatus::ReconciliationRequired { .. }
            ));
        }
        let status = f
            .driver(provider.clone(), None)
            .execute(&f.reference, &references(), &f.action, &actor())
            .await
            .unwrap()
            .status;
        assert!(matches!(
            status,
            GovernedProviderStatus::InFlight { .. }
                | GovernedProviderStatus::ReconciliationRequired { .. }
        ));
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            f.coordinator.snapshot().await.unwrap().roots[&f.reference.execution_id().to_string()]
                .active_attempts,
            1
        );
    }
}
#[tokio::test]
async fn result_write_interruption_recovers_only_persisted_evidence() {
    for timing in [FaultTiming::Before, FaultTiming::After] {
        let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
        let faults = Arc::new(FaultStore::new(state));
        let provider = Arc::new(Counting::new(Mode::Success));
        let f = fixture(faults.clone(), provider.clone(), false, config()).await;
        faults
            .fail_next(
                KeyKind::Custom(RESULT_KIND.into()),
                WriteOperation::CheckAndSet,
                timing,
            )
            .unwrap();
        let observed = f
            .driver(provider.clone(), None)
            .execute(&f.reference, &references(), &f.action, &actor())
            .await
            .unwrap();
        match timing {
            FaultTiming::Before => assert!(matches!(
                observed.status,
                GovernedProviderStatus::InFlight { .. }
            )),
            FaultTiming::After => completed(&observed.status),
        }
        let repeated = f
            .driver(provider.clone(), None)
            .execute(&f.reference, &references(), &f.action, &actor())
            .await
            .unwrap();
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
        if matches!(timing, FaultTiming::After) {
            completed(&repeated.status);
        }
    }
}
#[tokio::test]
async fn outcome_settlement_ack_loss_is_repaired_without_invoking_again() {
    let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let faults = Arc::new(FaultStore::new(state));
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
    provider.entered.notified().await;
    faults
        .fail_next(
            KeyKind::Custom(COORDINATOR_KIND.into()),
            WriteOperation::CompareAndSwap,
            FaultTiming::After,
        )
        .unwrap();
    provider.release.add_permits(1);
    completed(&task.await.unwrap().unwrap().status);
    completed(
        &f.driver(provider.clone(), None)
            .inspect(&f.reference, &actor())
            .await
            .unwrap()
            .unwrap()
            .status,
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        f.coordinator.snapshot().await.unwrap().roots[&f.reference.execution_id().to_string()]
            .active_attempts,
        0
    );
}
#[tokio::test]
async fn known_rejection_retries_spend_new_units_and_preserve_results() {
    let provider = Arc::new(Counting::new(Mode::RejectFirst));
    let f = fixture(
        Arc::new(MemoryStateStore::new()),
        provider.clone(),
        true,
        config(),
    )
    .await;
    let result = f
        .driver(provider.clone(), None)
        .execute(&f.reference, &references(), &f.action, &actor())
        .await
        .unwrap();
    completed(&result.status);
    assert_eq!(result.attempts, 2);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        f.coordinator.snapshot().await.unwrap().roots[&f.reference.execution_id().to_string()]
            .spent_units,
        2
    );
}
#[tokio::test]
async fn changed_input_actor_and_binding_are_refused_before_any_effect() {
    let provider = Arc::new(Counting::new(Mode::Success));
    let f = fixture(
        Arc::new(MemoryStateStore::new()),
        provider.clone(),
        false,
        config(),
    )
    .await;
    let mut action = f.action.clone();
    action.payload = serde_json::json!({"changed":true});
    assert!(
        f.driver(provider.clone(), None)
            .execute(&f.reference, &references(), &action, &actor())
            .await
            .is_err()
    );
    assert!(
        f.driver(provider.clone(), None)
            .execute(
                &f.reference,
                &references(),
                &f.action,
                &PrincipalIdentity::new("other", PrincipalKind::Agent).unwrap()
            )
            .await
            .is_err()
    );
    completed(
        &f.driver(provider.clone(), None)
            .execute(&f.reference, &references(), &f.action, &actor())
            .await
            .unwrap()
            .status,
    );
    let changed = BoundProvider::new_trusted(
        provider.clone(),
        &endpoint(),
        "work",
        "definition-v2",
        vec![],
    )
    .unwrap();
    let driver = GovernedProviderExecutor::new(
        f.state.clone(),
        f.coordinator.clone(),
        f.contexts.clone(),
        changed,
        config(),
        f.clock.clone(),
        None,
    )
    .unwrap();
    assert!(matches!(
        driver
            .execute(&f.reference, &references(), &f.action, &actor())
            .await,
        Err(GovernedProviderError::Conflict)
    ));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}
#[tokio::test]
async fn encrypted_receipts_and_digest_pins_detect_result_tampering() {
    let provider = Arc::new(Counting::new(Mode::Success));
    let f = fixture(
        Arc::new(MemoryStateStore::new()),
        provider.clone(),
        false,
        config(),
    )
    .await;
    let encryptor = Arc::new(PayloadEncryptor::new(
        parse_master_key(&"01".repeat(32)).unwrap(),
    ));
    completed(
        &f.driver(provider.clone(), Some(encryptor.clone()))
            .execute(&f.reference, &references(), &f.action, &actor())
            .await
            .unwrap()
            .status,
    );
    let operation = f
        .state
        .get(&key(
            &f,
            OPERATION_KIND,
            f.reference.execution_id().to_string(),
        ))
        .await
        .unwrap()
        .unwrap();
    assert!(!operation.contains("request-secret"));
    let output_key = key(&f, RESULT_KIND, attempt(f.reference.execution_id(), 0));
    let raw = f.state.get(&output_key).await.unwrap().unwrap();
    assert!(!raw.contains("receipt-secret"));
    let mut value = encryptor.decrypt_json(&raw).unwrap();
    value["outcome"]["Executed"]["body"]["secret"] = serde_json::json!("corrupt");
    serde_json::from_value::<ActionOutcome>(value["outcome"].clone()).unwrap();
    f.state
        .set(&output_key, &encryptor.encrypt_json(&value).unwrap(), None)
        .await
        .unwrap();
    assert!(
        f.driver(provider.clone(), Some(encryptor))
            .inspect(&f.reference, &actor())
            .await
            .is_err()
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}
#[tokio::test]
async fn completed_results_remain_inspectable_after_expiry_and_revocation() {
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
    f.coordinator
        .change(
            "revoke",
            AuthorityChange::RevokePermit {
                permit_id: "permit".into(),
                expected_revision: 1,
            },
            "issuer",
            "stop",
        )
        .await
        .unwrap();
    f.clock.advance_to(Duration::from_secs(20)).unwrap();
    completed(
        &f.driver(provider.clone(), None)
            .inspect(&f.reference, &actor())
            .await
            .unwrap()
            .unwrap()
            .status,
    );
    completed(
        &f.driver(provider.clone(), None)
            .execute(&f.reference, &references(), &f.action, &actor())
            .await
            .unwrap()
            .status,
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn replacement_preserves_backoff_and_rechecks_revocation_before_retry() {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};
    for revoked in [false, true] {
        let provider = Arc::new(Counting::new(Mode::RejectFirst));
        let mut settings = config();
        settings.retry_strategy = RetryStrategy::Constant {
            delay: Duration::from_secs(2),
        };
        let f = fixture(
            Arc::new(MemoryStateStore::new()),
            provider.clone(),
            true,
            settings,
        )
        .await;
        let refs = references();
        let principal = actor();
        let driver = f.driver(provider.clone(), None);
        let mut first = Box::pin(driver.execute(&f.reference, &refs, &f.action, &principal));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(matches!(first.as_mut().poll(&mut cx), Poll::Pending));
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
        assert!(matches!(
            driver
                .inspect(&f.reference, &principal)
                .await
                .unwrap()
                .unwrap()
                .status,
            GovernedProviderStatus::AwaitingRetry {
                not_before_ms: 2100
            }
        ));
        drop(first);
        let replacement = f.driver(provider.clone(), None);
        let mut resumed = Box::pin(replacement.execute(&f.reference, &refs, &f.action, &principal));
        assert!(matches!(resumed.as_mut().poll(&mut cx), Poll::Pending));
        f.clock.advance_to(Duration::from_millis(1999)).unwrap();
        assert!(matches!(resumed.as_mut().poll(&mut cx), Poll::Pending));
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
        if revoked {
            f.coordinator
                .change(
                    "stop-retry",
                    AuthorityChange::RevokePermit {
                        permit_id: "permit".into(),
                        expected_revision: 1,
                    },
                    "issuer",
                    "stop",
                )
                .await
                .unwrap();
        }
        f.clock.advance_to(Duration::from_secs(2)).unwrap();
        let result = resumed.await;
        if revoked {
            assert!(matches!(result, Err(GovernedProviderError::Admission(_))));
            assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
        } else {
            completed(&result.unwrap().status);
            assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
        }
    }
}

#[tokio::test]
async fn lost_registration_ack_never_issues_a_replacement_send() {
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
    assert!(matches!(
        f.driver(provider.clone(), None)
            .execute(&f.reference, &references(), &f.action, &actor())
            .await
            .unwrap()
            .status,
        GovernedProviderStatus::InFlight { .. }
    ));
    assert!(matches!(
        f.driver(provider.clone(), None)
            .execute(&f.reference, &references(), &f.action, &actor())
            .await
            .unwrap()
            .status,
        GovernedProviderStatus::InFlight { .. }
    ));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        f.coordinator.snapshot().await.unwrap().roots[&f.reference.execution_id().to_string()]
            .active_attempts,
        1
    );
}

#[tokio::test]
async fn real_http_result_is_recovered_without_a_second_network_invocation() {
    use axum::{Json, Router, routing::post};
    let received = Arc::new(Mutex::new(Vec::<Action>::new()));
    let handler_received = received.clone();
    let router = Router::new().route(
        "/execute",
        post(move |Json(action): Json<Action>| {
            let received = handler_received.clone();
            async move {
                received.lock().unwrap().push(action.clone());
                Json(serde_json::json!({"receipt":"network-receipt","action_id":action.id}))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let provider = Arc::new(HttpProvider {
        client: reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap(),
        url: format!("http://{address}/execute"),
    });
    let f = fixture(
        Arc::new(MemoryStateStore::new()),
        provider.clone(),
        false,
        config(),
    )
    .await;
    let selected: Arc<dyn DynProvider> = provider.clone();
    let catalog = acteon_executor::catalog::QualifiedProviderCatalog::new_trusted(vec![bound(
        selected.clone(),
        false,
    )])
    .unwrap();
    let replacement: Arc<dyn DynProvider> = Arc::new(HttpProvider {
        client: reqwest::Client::new(),
        url: provider.url.clone(),
    });
    assert!(catalog.resolve(&f.action, &replacement).is_err());
    assert_eq!(f.action.provider.as_str(), "original");
    let qualified = catalog.resolve(&f.action, &selected).unwrap().clone();
    let driver = GovernedProviderExecutor::new(
        f.state.clone(),
        f.coordinator.clone(),
        f.contexts.clone(),
        qualified,
        f.settings.clone(),
        f.clock.clone(),
        None,
    )
    .unwrap();
    let first = driver
        .execute(&f.reference, &references(), &f.action, &actor())
        .await
        .unwrap();
    let recovered = f
        .driver(provider, None)
        .inspect(&f.reference, &actor())
        .await
        .unwrap()
        .unwrap();
    completed(&first.status);
    completed(&recovered.status);
    assert_eq!(
        serde_json::to_value(first).unwrap(),
        serde_json::to_value(recovered).unwrap()
    );
    {
        let actual = received.lock().unwrap();
        assert_eq!(actual.len(), 1);
        assert_eq!(actual[0].id, f.action.id);
        assert_eq!(actual[0].payload, f.action.payload);
    }
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
}

#[tokio::test]
async fn evidence_is_immutable_and_repeated_settlement_releases_capacity_once() {
    use acteon_governance::{AttemptEvidenceReference, AttemptStatus};
    let provider = Arc::new(Counting::new(Mode::Success));
    let f = fixture(
        Arc::new(MemoryStateStore::new()),
        provider.clone(),
        false,
        config(),
    )
    .await;
    completed(
        &f.driver(provider, None)
            .execute(&f.reference, &references(), &f.action, &actor())
            .await
            .unwrap()
            .status,
    );
    let snapshot = f.coordinator.snapshot().await.unwrap();
    let id = attempt(f.reference.execution_id(), 0);
    let start = &snapshot.starts[&id];
    let evidence = start.evidence.clone().unwrap();
    f.coordinator
        .settle_with_evidence(&id, &start.token, AttemptStatus::Settled, evidence.clone())
        .await
        .unwrap();
    assert!(
        f.coordinator
            .settle_with_evidence(
                &id,
                &start.token,
                AttemptStatus::Settled,
                AttemptEvidenceReference {
                    id: evidence.id,
                    digest: "f".repeat(64)
                }
            )
            .await
            .is_err()
    );
    let root =
        &f.coordinator.snapshot().await.unwrap().roots[&f.reference.execution_id().to_string()];
    assert_eq!(root.active_attempts, 0);
    assert_eq!(root.spent_units, 1);
}

#[tokio::test]
async fn historical_observation_cannot_authorize_an_expired_effect() {
    use acteon_governance::permit::PermittedAttempt;
    let provider = Arc::new(Counting::new(Mode::Success));
    let f = fixture(
        Arc::new(MemoryStateStore::new()),
        provider.clone(),
        false,
        config(),
    )
    .await;
    f.clock.advance_to(Duration::from_secs(20)).unwrap();
    let historical = f
        .contexts
        .recover_reference_for_observation(&f.reference)
        .await
        .unwrap();
    assert!(
        f.contexts
            .recover_reference(&f.reference, 20_100)
            .await
            .is_err()
    );
    assert!(
        f.coordinator
            .register_permitted_attempt(PermittedAttempt {
                id: "expired-attempt",
                context: &historical,
                permits: &references(),
                effect: bound(provider.clone(), false).effect(),
                request_digest: f.reference.request_digest(),
                units: 1,
                clock: f.clock.as_ref(),
            })
            .await
            .is_err()
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    assert!(f.coordinator.snapshot().await.unwrap().starts.is_empty());
}

#[tokio::test]
#[ignore = "requires ACTEON_GOVERNANCE_REDIS_URL; explicitly run against real Redis"]
async fn independent_redis_workers_observe_one_provider_attempt() {
    use acteon_state_redis::{RedisConfig, RedisStateStore};
    let settings = RedisConfig {
        url: std::env::var("ACTEON_GOVERNANCE_REDIS_URL").unwrap(),
        prefix: format!("governed-provider-{}", uuid::Uuid::new_v4()),
        ..Default::default()
    };
    let state: Arc<dyn StateStore> = Arc::new(RedisStateStore::new(&settings).unwrap());
    let peer: Arc<dyn StateStore> = Arc::new(RedisStateStore::new(&settings).unwrap());
    independent_provider_contract(state, peer).await;
}

#[tokio::test]
async fn independent_memory_workers_observe_one_provider_attempt() {
    let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    independent_provider_contract(state.clone(), state).await;
}

#[tokio::test]
#[ignore = "requires DATABASE_URL; independent PostgreSQL clients"]
async fn independent_postgres_workers_observe_one_provider_attempt() {
    use acteon_state_postgres::{PostgresConfig, PostgresStateStore};
    let config = PostgresConfig {
        url: std::env::var("DATABASE_URL").expect("PostgreSQL URL required"),
        table_prefix: format!("provider_contract_{}_", uuid::Uuid::new_v4().simple()),
        ..Default::default()
    };
    independent_provider_contract(
        Arc::new(PostgresStateStore::new(config.clone()).await.unwrap()),
        Arc::new(PostgresStateStore::new(config.clone()).await.unwrap()),
    )
    .await;
    let pool = sqlx::PgPool::connect(&config.url).await.unwrap();
    // Only the tables created for this UUID-scoped test fixture.
    for suffix in ["state", "locks", "timeout_index", "chain_ready_index"] {
        sqlx::query(&format!(
            "DROP TABLE public.{}{suffix}",
            config.table_prefix
        ))
        .execute(&pool)
        .await
        .unwrap();
    }
    pool.close().await;
}

#[cfg(feature = "dynamodb")]
#[tokio::test]
#[ignore = "requires DYNAMODB_ENDPOINT; independent DynamoDB Local clients"]
async fn independent_dynamodb_workers_observe_one_provider_attempt() {
    use acteon_state_dynamodb::{DynamoConfig, DynamoStateStore, build_client, create_table};
    let config = DynamoConfig {
        endpoint_url: Some(
            std::env::var("DYNAMODB_ENDPOINT").expect("DynamoDB Local endpoint required"),
        ),
        table_name: format!("provider_contract_{}", uuid::Uuid::new_v4().simple()),
        key_prefix: format!("provider_contract_{}", uuid::Uuid::new_v4().simple()),
        ..Default::default()
    };
    let client = build_client(&config).await;
    create_table(&client, &config.table_name).await.unwrap();
    independent_provider_contract(
        Arc::new(DynamoStateStore::new(&config).await.unwrap()),
        Arc::new(DynamoStateStore::new(&config).await.unwrap()),
    )
    .await;
    client
        .delete_table()
        .table_name(&config.table_name)
        .send()
        .await
        .unwrap();
}

#[tokio::test]
async fn credential_revocation_during_durable_backoff_blocks_the_real_provider_retry() {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};
    let provider = Arc::new(Counting::new(Mode::RejectFirst));
    let mut settings = config();
    settings.retry_strategy = RetryStrategy::Constant {
        delay: Duration::from_secs(2),
    };
    let mut f = fixture(
        Arc::new(MemoryStateStore::new()),
        provider.clone(),
        true,
        settings,
    )
    .await;
    bind_credential(&mut f, provider.clone()).await;
    let driver = f
        .driver(provider.clone(), None)
        .require_credential_authority();
    let refs = references();
    let principal = actor();
    let mut execution = Box::pin(driver.execute(&f.reference, &refs, &f.action, &principal));
    assert!(matches!(
        execution
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop())),
        Poll::Pending
    ));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    f.coordinator
        .change(
            "credential-revoke",
            AuthorityChange::RevokeCredential {
                credential_id: "key".into(),
                expected_revision: 1,
            },
            "issuer",
            "stop",
        )
        .await
        .unwrap();
    f.clock.advance_to(Duration::from_secs(2)).unwrap();
    assert!(matches!(
        execution.await,
        Err(GovernedProviderError::Admission(_))
    ));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        f.coordinator.snapshot().await.unwrap().roots[&f.reference.execution_id().to_string()]
            .spent_units,
        1
    );
}
