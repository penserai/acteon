use acteon_core::{Action, TenantContext};
use acteon_executor::dlq::{
    recovery::{DeadLetterClaim, DeadLetterCommand, DeadLetterRecoveryError, DeadLetterStatus},
    store::StateDeadLetterSink,
};
use acteon_executor::{DeadLetterEntry, DeadLetterQueue, DeadLetterSelection, DeadLetterSink};
use acteon_state::{
    KeyKind, StateStore,
    testing::faults::{FaultStore, FaultTiming, WriteOperation},
};
use acteon_state_memory::MemoryStateStore;
use acteon_time::{Clock, ManualClock};
use chrono::{TimeZone, Utc};
use std::{sync::Arc, time::Duration};

fn clock() -> Arc<ManualClock> {
    Arc::new(ManualClock::new(
        Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap(),
    ))
}
fn selection() -> DeadLetterSelection {
    DeadLetterSelection {
        scope: TenantContext::new("prod", "tenant"),
        operations: vec![("email".into(), "send".into())],
    }
}
fn entry(clock: &dyn Clock) -> DeadLetterEntry {
    DeadLetterEntry {
        failed_provider: None,
        id: uuid::Uuid::new_v4().to_string(),
        action: Action::new(
            "prod",
            "tenant",
            "email",
            "send",
            serde_json::json!({"recover":"original payload"}),
        ),
        error: "provider failed".into(),
        attempts: 3,
        timestamp: clock.now().into(),
    }
}
fn claim_command(owner: &str) -> DeadLetterCommand {
    DeadLetterCommand::Claim {
        request_id: uuid::Uuid::new_v4().to_string(),
        owner: owner.into(),
        lease_seconds: 10,
    }
}
async fn claim(
    sink: &dyn DeadLetterSink,
    id: &str,
    command: &DeadLetterCommand,
) -> DeadLetterClaim {
    match sink
        .transition(&selection(), id, command)
        .await
        .unwrap()
        .record
        .status
    {
        DeadLetterStatus::Claimed { claim, .. } => claim,
        status => panic!("unexpected status: {status:?}"),
    }
}
fn sinks(clock: &Arc<ManualClock>) -> Vec<Arc<dyn DeadLetterSink>> {
    vec![
        Arc::new(DeadLetterQueue::with_clock_and_retention(
            clock.clone(),
            Some(Duration::from_secs(20)),
        )),
        Arc::new(StateDeadLetterSink::new(
            Arc::new(MemoryStateStore::new()),
            clock.clone(),
            Some(Duration::from_secs(20)),
        )),
    ]
}

#[tokio::test]
async fn claims_are_idempotent_expire_without_extending_failure_retention_and_fence_old_tokens() {
    for durable in [false, true] {
        let clock = clock();
        let sink = sinks(&clock).remove(usize::from(durable));
        let original = entry(clock.as_ref());
        sink.push_entry(original.clone()).await.unwrap();
        let command = claim_command("operator");
        let first = claim(sink.as_ref(), &original.id, &command).await;
        clock.advance_to(Duration::from_secs(9)).unwrap();
        assert_eq!(claim(sink.as_ref(), &original.id, &command).await, first);
        assert!(
            sink.transition(&selection(), &original.id, &claim_command("other"))
                .await
                .is_err()
        );
        clock.advance_to(Duration::from_secs(10)).unwrap();
        assert!(
            sink.transition(&selection(), &original.id, &command)
                .await
                .is_err()
        );
        let second = claim(sink.as_ref(), &original.id, &claim_command("other")).await;
        assert_ne!(first.token, second.token);
        assert!(
            sink.transition(
                &selection(),
                &original.id,
                &DeadLetterCommand::StartReplay { claim: first }
            )
            .await
            .is_err()
        );
        let record = sink
            .inspect(&selection(), &original.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.entry.timestamp, original.timestamp);
        assert_eq!(record.entry.action.payload, original.action.payload);
        clock.advance_to(Duration::from_secs(20)).unwrap();
        assert_eq!(sink.cleanup_expired().await, 1);
        assert!(
            sink.inspect(&selection(), &original.id)
                .await
                .unwrap()
                .is_none()
        );
    }
}

#[tokio::test]
async fn replay_intent_survives_expiry_and_resolution_preserves_payload_and_outcome() {
    for durable in [false, true] {
        let clock = clock();
        let sink = sinks(&clock).remove(usize::from(durable));
        let original = entry(clock.as_ref());
        sink.push_entry(original.clone()).await.unwrap();
        let claim = claim(sink.as_ref(), &original.id, &claim_command("operator")).await;
        let start = DeadLetterCommand::StartReplay {
            claim: claim.clone(),
        };
        assert!(
            sink.transition(&selection(), &original.id, &start)
                .await
                .unwrap()
                .applied
        );
        assert!(
            !sink
                .transition(&selection(), &original.id, &start)
                .await
                .unwrap()
                .applied
        );
        clock.advance_to(Duration::from_secs(100)).unwrap();
        assert_eq!(sink.cleanup_expired().await, 0);
        assert!(
            sink.transition(&selection(), &original.id, &claim_command("other"))
                .await
                .is_err()
        );
        let outcome = serde_json::json!({"status":"executed", "receipt":"provider-42"});
        let finish = DeadLetterCommand::CompleteReplay {
            claim: claim.clone(),
            outcome: outcome.clone(),
        };
        assert!(
            sink.transition(&selection(), &original.id, &finish)
                .await
                .unwrap()
                .applied
        );
        assert!(
            !sink
                .transition(&selection(), &original.id, &finish)
                .await
                .unwrap()
                .applied
        );
        assert!(
            !sink
                .transition(&selection(), &original.id, &start)
                .await
                .unwrap()
                .applied
        );
        let ack = DeadLetterCommand::Acknowledge {
            claim,
            receipt: "confirmed provider-42".into(),
        };
        sink.transition(&selection(), &original.id, &ack)
            .await
            .unwrap();
        assert!(
            !sink
                .transition(&selection(), &original.id, &ack)
                .await
                .unwrap()
                .applied
        );
        assert_eq!(sink.len_selected(&selection()).await, 0);
        assert_eq!(sink.cleanup_expired().await, 0);
        let record = sink
            .inspect(&selection(), &original.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.entry.timestamp, original.timestamp);
        assert_eq!(record.entry.action.payload, original.action.payload);
        assert_eq!(record.replay_outcome, Some(outcome));
        clock.advance_to(Duration::from_secs(86_500)).unwrap();
        assert_eq!(sink.cleanup_expired().await, 1);
    }
}

#[tokio::test]
async fn inspection_pages_and_mutations_enforce_exact_scope_and_operation_grants() {
    let clock = clock();
    for sink in sinks(&clock) {
        let original = entry(clock.as_ref());
        sink.push_entry(original.clone()).await.unwrap();
        let mut selections = vec![selection(); 5];
        selections[0].scope.tenant = "other".into();
        selections[1].scope.namespace = "stage".into();
        selections[2].operations = vec![("sms".into(), "send".into())];
        selections[3].operations = vec![("email".into(), "read".into())];
        selections[4].scope.tenant = "tenant.child".into();
        for forbidden in selections {
            assert!(
                sink.inspect(&forbidden, &original.id)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(
                sink.page(&forbidden, None, 10)
                    .await
                    .unwrap()
                    .entries
                    .is_empty()
            );
            assert!(matches!(
                sink.transition(&forbidden, &original.id, &claim_command("operator"))
                    .await,
                Err(DeadLetterRecoveryError::NotFound)
            ));
        }
        assert_eq!(sink.len_selected(&selection()).await, 1);
    }
}

#[tokio::test]
async fn bounded_pages_advance_across_unauthorized_rows_without_losing_import_identity() {
    let clock = clock();
    for sink in sinks(&clock) {
        let mut ids = Vec::new();
        for index in 1..=7 {
            let mut original = entry(clock.as_ref());
            original.id = format!("00000000-0000-4000-8000-{index:012}");
            if index < 5 {
                original.action.provider = "sms".into();
            } else {
                ids.push(original.id.clone());
            }
            sink.push_entry(original.clone()).await.unwrap();
            sink.push_entry(original.clone()).await.unwrap();
            original.error = "different failure".into();
            assert!(sink.push_entry(original).await.is_err());
        }
        let mut cursor = None;
        let mut seen = Vec::new();
        let mut empty_continuations = 0;
        for _ in 0..10 {
            let page = sink.page(&selection(), cursor.as_deref(), 2).await.unwrap();
            assert!(page.examined <= 3);
            if page.entries.is_empty() && page.next_cursor.is_some() {
                empty_continuations += 1;
            }
            seen.extend(page.entries.into_iter().map(|record| record.entry.id));
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        assert!(cursor.is_none());
        assert!(empty_continuations > 0);
        assert_eq!(seen, ids);
    }
}

#[tokio::test]
async fn concurrent_replicas_admit_one_claim_and_one_replay_start() {
    let clock = clock();
    let store = Arc::new(MemoryStateStore::new());
    let first = StateDeadLetterSink::new(store.clone(), clock.clone(), None);
    let second = StateDeadLetterSink::new(store, clock.clone(), None);
    let original = entry(clock.as_ref());
    first.push_entry(original.clone()).await.unwrap();
    let scope = selection();
    let a = claim_command("a");
    let b = claim_command("b");
    let (a, b) = tokio::join!(
        first.transition(&scope, &original.id, &a),
        second.transition(&scope, &original.id, &b)
    );
    assert_ne!(a.is_ok(), b.is_ok());
    let claim = match a.or(b).unwrap().record.status {
        DeadLetterStatus::Claimed { claim, .. } => claim,
        _ => unreachable!(),
    };
    let start = DeadLetterCommand::StartReplay { claim };
    let (a, b) = tokio::join!(
        first.transition(&scope, &original.id, &start),
        second.transition(&scope, &original.id, &start)
    );
    assert_ne!(a.unwrap().applied, b.unwrap().applied);
}

#[tokio::test]
async fn lost_commit_responses_preserve_recovery_without_reauthorizing_provider_execution() {
    for timing in [FaultTiming::Before, FaultTiming::After] {
        let clock = clock();
        let store = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
        let sink = StateDeadLetterSink::new(store.clone(), clock.clone(), None);
        let original = entry(clock.as_ref());
        sink.push_entry(original.clone()).await.unwrap();
        let command = claim_command("operator");
        store
            .fail_next(
                KeyKind::Custom("dead_letter_v2".into()),
                WriteOperation::ConditionalBatch,
                timing,
            )
            .unwrap();
        assert!(
            sink.transition(&selection(), &original.id, &command)
                .await
                .is_err()
        );
        let claim = claim(&sink, &original.id, &command).await;
        let start = DeadLetterCommand::StartReplay {
            claim: claim.clone(),
        };
        store
            .fail_next(
                KeyKind::Custom("dead_letter_v2".into()),
                WriteOperation::ConditionalBatch,
                timing,
            )
            .unwrap();
        assert!(
            sink.transition(&selection(), &original.id, &start)
                .await
                .is_err()
        );
        let retried = sink
            .transition(&selection(), &original.id, &start)
            .await
            .unwrap();
        assert_eq!(retried.applied, timing == FaultTiming::Before);
        let restarted = StateDeadLetterSink::new(store.clone(), clock.clone(), None);
        assert!(
            !restarted
                .transition(&selection(), &original.id, &start)
                .await
                .unwrap()
                .applied
        );
        let outcome = serde_json::json!({"receipt":"recovered provider result"});
        let finish = DeadLetterCommand::CompleteReplay {
            claim: claim.clone(),
            outcome: outcome.clone(),
        };
        store
            .fail_next(
                KeyKind::Custom("dead_letter_v2".into()),
                WriteOperation::ConditionalBatch,
                timing,
            )
            .unwrap();
        assert!(
            restarted
                .transition(&selection(), &original.id, &finish)
                .await
                .is_err()
        );
        restarted
            .transition(&selection(), &original.id, &finish)
            .await
            .unwrap();
        let ack = DeadLetterCommand::Acknowledge {
            claim,
            receipt: "operator reconciled provider outcome".into(),
        };
        store
            .fail_next(
                KeyKind::Custom("dead_letter_v2".into()),
                WriteOperation::ConditionalBatch,
                timing,
            )
            .unwrap();
        assert!(
            restarted
                .transition(&selection(), &original.id, &ack)
                .await
                .is_err()
        );
        restarted
            .transition(&selection(), &original.id, &ack)
            .await
            .unwrap();
        let retained = restarted
            .inspect(&selection(), &original.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(retained.entry.timestamp, original.timestamp);
        assert_eq!(retained.entry.action.payload, original.action.payload);
        assert_eq!(retained.replay_outcome, Some(outcome));
    }
}

#[tokio::test]
async fn cancelled_transition_after_commit_is_recoverable_after_restart() {
    let clock = clock();
    let store = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
    let sink = Arc::new(StateDeadLetterSink::new(store.clone(), clock.clone(), None));
    let original = entry(clock.as_ref());
    sink.push_entry(original.clone()).await.unwrap();
    let claim = claim(sink.as_ref(), &original.id, &claim_command("operator")).await;
    let start = DeadLetterCommand::StartReplay { claim };
    let _resume = store
        .pause_next(
            KeyKind::Custom("dead_letter_v2".into()),
            WriteOperation::ConditionalBatch,
            FaultTiming::After,
        )
        .unwrap();
    let task = tokio::spawn({
        let sink = sink.clone();
        let id = original.id.clone();
        let start = start.clone();
        async move { sink.transition(&selection(), &id, &start).await }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while store.consumed() == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let restarted = StateDeadLetterSink::new(store, clock, None);
    assert!(
        !restarted
            .transition(&selection(), &original.id, &start)
            .await
            .unwrap()
            .applied
    );
    assert_eq!(
        restarted
            .inspect(&selection(), &original.id)
            .await
            .unwrap()
            .unwrap()
            .entry
            .timestamp,
        original.timestamp
    );
}

async fn backend_contract(store: Arc<dyn StateStore>, peer: Arc<dyn StateStore>) {
    let clock = clock();
    let first = StateDeadLetterSink::new(store.clone(), clock.clone(), None);
    let second = StateDeadLetterSink::new(peer.clone(), clock.clone(), None);
    let original = entry(clock.as_ref());
    first.push_entry(original.clone()).await.unwrap();
    let command = claim_command("operator");
    let owner = claim(&first, &original.id, &command).await;
    assert_eq!(claim(&second, &original.id, &command).await, owner);
    assert!(
        second
            .transition(&selection(), &original.id, &claim_command("competitor"))
            .await
            .is_err()
    );
    let start = DeadLetterCommand::StartReplay {
        claim: owner.clone(),
    };
    let scope = selection();
    let (a, b) = tokio::join!(
        first.transition(&scope, &original.id, &start),
        second.transition(&scope, &original.id, &start)
    );
    assert_ne!(a.unwrap().applied, b.unwrap().applied);
    let outcome = serde_json::json!({"receipt":"provider-confirmed"});
    second
        .transition(
            &scope,
            &original.id,
            &DeadLetterCommand::CompleteReplay {
                claim: owner.clone(),
                outcome: outcome.clone(),
            },
        )
        .await
        .unwrap();
    let ack = DeadLetterCommand::Acknowledge {
        claim: owner,
        receipt: "confirmed".into(),
    };
    first.transition(&scope, &original.id, &ack).await.unwrap();
    assert!(
        !second
            .transition(&scope, &original.id, &ack)
            .await
            .unwrap()
            .applied
    );
    let mut after = None;
    let mut found = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    for _ in 0..2000 {
        let page = tokio::time::timeout_at(deadline, second.page(&scope, after.as_deref(), 32))
            .await
            .unwrap()
            .unwrap();
        for record in page.entries {
            if record.entry.id == original.id {
                assert_eq!(record.entry.timestamp, original.timestamp);
                assert_eq!(record.replay_outcome, Some(outcome.clone()));
                assert!(record.resolved());
                found = true;
            }
        }
        after = page.next_cursor;
        if after.is_none() {
            break;
        }
    }
    assert!(
        after.is_none(),
        "backend discovery did not finish within its test budget"
    );
    assert!(found);
    let mut forbidden = selection();
    forbidden.scope.tenant = "other".into();
    assert!(
        second
            .inspect(&forbidden, &original.id)
            .await
            .unwrap()
            .is_none()
    );
    // Remove only this test's UUID-addressed canonical row.
    peer.delete(&acteon_state::StateKey::new(
        "prod",
        "tenant",
        KeyKind::Custom("dead_letter_v2".into()),
        &original.id,
    ))
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires REDIS_URL; independent Redis clients"]
async fn redis_recovery_contract() {
    use acteon_state_redis::{RedisConfig, RedisStateStore};
    let config = RedisConfig {
        url: std::env::var("REDIS_URL").unwrap(),
        prefix: format!("dlq-contract-{}", uuid::Uuid::new_v4()),
        ..Default::default()
    };
    backend_contract(
        Arc::new(RedisStateStore::new(&config).unwrap()),
        Arc::new(RedisStateStore::new(&config).unwrap()),
    )
    .await;
}

#[tokio::test]
#[ignore = "requires DATABASE_URL; independent PostgreSQL clients"]
async fn postgres_recovery_contract() {
    use acteon_state_postgres::{PostgresConfig, PostgresStateStore};
    let config = PostgresConfig {
        url: std::env::var("DATABASE_URL").unwrap(),
        table_prefix: format!("dlq_contract_{}_", uuid::Uuid::new_v4().simple()),
        ..Default::default()
    };
    backend_contract(
        Arc::new(PostgresStateStore::new(config.clone()).await.unwrap()),
        Arc::new(PostgresStateStore::new(config.clone()).await.unwrap()),
    )
    .await;
    let pool = sqlx::PgPool::connect(&config.url).await.unwrap();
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
async fn dynamodb_recovery_contract() {
    use acteon_state_dynamodb::{DynamoConfig, DynamoStateStore, build_client, create_table};
    let config = DynamoConfig {
        endpoint_url: Some(std::env::var("DYNAMODB_ENDPOINT").unwrap()),
        table_name: format!("dlq_contract_{}", uuid::Uuid::new_v4().simple()),
        ..Default::default()
    };
    let client = build_client(&config).await;
    create_table(&client, &config.table_name).await.unwrap();
    backend_contract(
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
async fn reconciliation_fences_attempts_and_retains_claimant_and_resolver() {
    let clock = clock();
    for sink in sinks(&clock) {
        let original = entry(clock.as_ref());
        sink.push_entry(original.clone()).await.unwrap();
        let token = claim(sink.as_ref(), &original.id, &claim_command("alice")).await;
        let resolve = DeadLetterCommand::Reconcile {
            expected_claim: token.clone(),
            resolved_by: "bob".into(),
            evidence: "independently verified".into(),
            discard: false,
        };
        assert!(
            sink.transition(&selection(), &original.id, &resolve)
                .await
                .is_err()
        );
        sink.transition(
            &selection(),
            &original.id,
            &DeadLetterCommand::StartReplay {
                claim: token.clone(),
            },
        )
        .await
        .unwrap();
        let stale = DeadLetterCommand::Reconcile {
            expected_claim: DeadLetterClaim {
                token: "stale".into(),
                owner: "alice".into(),
            },
            resolved_by: "bob".into(),
            evidence: "independently verified".into(),
            discard: false,
        };
        assert!(
            sink.transition(&selection(), &original.id, &stale)
                .await
                .is_err()
        );
        let result = sink
            .transition(&selection(), &original.id, &resolve)
            .await
            .unwrap();
        let DeadLetterStatus::Acknowledged {
            claim, resolved_by, ..
        } = result.record.status
        else {
            panic!("not acknowledged");
        };
        assert_eq!(claim, token);
        assert_eq!(resolved_by, "bob");
        assert!(
            !sink
                .transition(&selection(), &original.id, &resolve)
                .await
                .unwrap()
                .applied
        );
        assert!(
            sink.transition(
                &selection(),
                &original.id,
                &DeadLetterCommand::StartReplay { claim: token }
            )
            .await
            .is_err()
        );
        assert_eq!(
            sink.inspect(&selection(), &original.id)
                .await
                .unwrap()
                .unwrap()
                .entry
                .action
                .payload,
            original.action.payload
        );
    }
}

#[tokio::test]
async fn late_provider_result_retains_resolution_without_reopening_or_extending_retention() {
    let clock = clock();
    for sink in sinks(&clock) {
        let original = entry(clock.as_ref());
        sink.push_entry(original.clone()).await.unwrap();
        let claim = claim(sink.as_ref(), &original.id, &claim_command("alice")).await;
        sink.transition(
            &selection(),
            &original.id,
            &DeadLetterCommand::StartReplay {
                claim: claim.clone(),
            },
        )
        .await
        .unwrap();
        let resolved = sink
            .transition(
                &selection(),
                &original.id,
                &DeadLetterCommand::Reconcile {
                    expected_claim: claim.clone(),
                    resolved_by: "bob".into(),
                    evidence: "verified independently".into(),
                    discard: true,
                },
            )
            .await
            .unwrap()
            .record;
        clock
            .advance_to(clock.monotonic() + Duration::from_secs(5))
            .unwrap();
        let outcome = serde_json::json!({"provider_receipt":"late result"});
        let complete = DeadLetterCommand::CompleteReplay {
            claim: claim.clone(),
            outcome: outcome.clone(),
        };
        let late = sink
            .transition(&selection(), &original.id, &complete)
            .await
            .unwrap();
        assert!(late.applied);
        assert_eq!(
            serde_json::to_value(&late.record.status).unwrap(),
            serde_json::to_value(&resolved.status).unwrap()
        );
        assert_eq!(late.record.replay_outcome, Some(outcome));
        assert!(
            !sink
                .transition(&selection(), &original.id, &complete)
                .await
                .unwrap()
                .applied
        );
        assert!(
            sink.transition(
                &selection(),
                &original.id,
                &DeadLetterCommand::CompleteReplay {
                    claim: claim.clone(),
                    outcome: serde_json::json!({"different":true})
                }
            )
            .await
            .is_err()
        );
        assert!(
            sink.transition(
                &selection(),
                &original.id,
                &DeadLetterCommand::StartReplay { claim }
            )
            .await
            .is_err()
        );
    }
}
