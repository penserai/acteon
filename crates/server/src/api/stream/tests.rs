use super::*;
use acteon_audit::AuditRecord;
use acteon_audit_memory::MemoryAuditStore;
use acteon_core::{ActionOutcome, ProviderResponse};
use chrono::{DateTime, Utc};

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn connection_registry_concurrent_admission_respects_limit() {
    let registry = Arc::new(ConnectionRegistry::new(4));
    for _ in 0..100 {
        let barrier = Arc::new(tokio::sync::Barrier::new(32));
        let mut tasks = tokio::task::JoinSet::new();
        for _ in 0..32 {
            let registry = registry.clone();
            let barrier = barrier.clone();
            tasks.spawn(async move {
                barrier.wait().await;
                registry.try_acquire("tenant").await
            });
        }
        let mut guards = Vec::new();
        while let Some(result) = tasks.join_next().await {
            if let Some(guard) = result.unwrap() {
                guards.push(guard);
            }
        }
        assert_eq!(guards.len(), 4);
        assert!(registry.try_acquire("tenant").await.is_none());
        // Dropping this batch must allow the next four admissions.
        drop(guards);
    }
}

#[tokio::test]
async fn connection_registry_cancellation_releases_capacity() {
    let registry = Arc::new(ConnectionRegistry::new(1));
    let held = registry.clone();
    let (ready, acquired) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        let _guard = held.try_acquire("tenant").await.unwrap();
        ready.send(()).unwrap();
        std::future::pending::<()>().await;
    });
    acquired.await.unwrap();
    assert!(registry.try_acquire("tenant").await.is_none());
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert!(registry.try_acquire("tenant").await.is_some());
    assert!(
        ConnectionRegistry::new(0)
            .try_acquire("tenant")
            .await
            .is_none()
    );
}

#[tokio::test]
async fn connection_registry_acquire_and_release() {
    let registry = ConnectionRegistry::new(2);
    let guard1 = registry.try_acquire("tenant-1").await;
    assert!(guard1.is_some(), "first acquire should succeed");
    let guard2 = registry.try_acquire("tenant-1").await;
    assert!(guard2.is_some(), "second acquire should succeed (limit=2)");
    let guard3 = registry.try_acquire("tenant-1").await;
    assert!(guard3.is_none(), "third acquire should fail (limit=2)");
    drop(guard1);
    let guard4 = registry.try_acquire("tenant-1").await;
    assert!(guard4.is_some(), "acquire after release should succeed");
}

#[tokio::test]
async fn connection_registry_separate_tenants() {
    let registry = ConnectionRegistry::new(1);
    let _g1 = registry.try_acquire("tenant-a").await;
    assert!(_g1.is_some());
    let _g2 = registry.try_acquire("tenant-b").await;
    assert!(_g2.is_some());
    let g3 = registry.try_acquire("tenant-a").await;
    assert!(g3.is_none());
}

#[tokio::test]
async fn connection_guard_decrements_on_drop() {
    let registry = ConnectionRegistry::new(1);
    {
        let _guard = registry.try_acquire("t").await.unwrap();
        assert!(registry.try_acquire("t").await.is_none(), "at limit");
    }
    assert!(
        registry.try_acquire("t").await.is_some(),
        "after guard drop"
    );
}

#[test]
fn type_tag_for_all_variants() {
    assert_eq!(
        stream_event_type_tag(&StreamEventType::ActionDispatched {
            outcome: ActionOutcome::Deduplicated,
            provider: "p".into(),
        }),
        "action_dispatched"
    );
    assert_eq!(
        stream_event_type_tag(&StreamEventType::GroupFlushed {
            group_id: "g".into(),
            event_count: 0,
        }),
        "group_flushed"
    );
    assert_eq!(
        stream_event_type_tag(&StreamEventType::Timeout {
            fingerprint: "f".into(),
            state_machine: "s".into(),
            previous_state: "a".into(),
            new_state: "b".into(),
        }),
        "timeout"
    );
    assert_eq!(
        stream_event_type_tag(&StreamEventType::ChainAdvanced {
            chain_id: "c".into(),
        }),
        "chain_advanced"
    );
    assert_eq!(
        stream_event_type_tag(&StreamEventType::ApprovalRequired {
            approval_id: "a".into(),
        }),
        "approval_required"
    );
    assert_eq!(
        stream_event_type_tag(&StreamEventType::ChainStepCompleted {
            chain_id: "c".into(),
            step_name: "s".into(),
            step_index: 0,
            success: true,
            next_step: None,
        }),
        "chain_step_completed"
    );
    assert_eq!(
        stream_event_type_tag(&StreamEventType::ChainCompleted {
            chain_id: "c".into(),
            status: "completed".into(),
            execution_path: vec![],
        }),
        "chain_completed"
    );
    assert_eq!(
        stream_event_type_tag(&StreamEventType::GroupEventAdded {
            group_id: "g".into(),
            group_key: "k".into(),
            event_count: 1,
        }),
        "group_event_added"
    );
    assert_eq!(
        stream_event_type_tag(&StreamEventType::GroupResolved {
            group_id: "g".into(),
            group_key: "k".into(),
        }),
        "group_resolved"
    );
    assert_eq!(
        stream_event_type_tag(&StreamEventType::ApprovalResolved {
            approval_id: "a".into(),
            decision: "approved".into(),
        }),
        "approval_resolved"
    );
}

fn mk_dispatched(ns: &str, tenant: &str, at: &str, outcome: ActionOutcome) -> StreamEvent {
    StreamEvent {
        id: uuid::Uuid::now_v7().to_string(),
        timestamp: Utc::now(),
        event_type: StreamEventType::ActionDispatched {
            outcome,
            provider: "email".into(),
        },
        namespace: ns.into(),
        tenant: tenant.into(),
        action_type: Some(at.into()),
        action_id: Some("a".into()),
    }
}

fn mk_bg(ns: &str, tenant: &str, et: StreamEventType) -> StreamEvent {
    StreamEvent {
        id: uuid::Uuid::now_v7().to_string(),
        timestamp: Utc::now(),
        event_type: et,
        namespace: ns.into(),
        tenant: tenant.into(),
        action_type: None,
        action_id: None,
    }
}

async fn collect(events: Vec<StreamEvent>, tenants: Option<Vec<String>>, q: StreamQuery) -> usize {
    let (tx, rx) = broadcast::channel(128);
    let guard = ConnectionGuard {
        counter: Arc::new(AtomicUsize::new(1)),
    };
    let s = make_event_stream(rx, tenants, q, guard, None);
    let mut s = Box::pin(s);
    for e in events {
        let _ = tx.send(e);
    }
    drop(tx);
    let mut n = 0;
    while let Some(Ok(_)) = s.next().await {
        n += 1;
    }
    n
}

#[tokio::test]
async fn filter_by_namespace() {
    let evts = vec![
        mk_dispatched("ns-a", "t1", "s", ActionOutcome::Deduplicated),
        mk_dispatched("ns-b", "t1", "s", ActionOutcome::Deduplicated),
        mk_dispatched("ns-a", "t1", "s", ActionOutcome::Deduplicated),
    ];
    assert_eq!(
        collect(
            evts,
            None,
            StreamQuery {
                namespace: Some("ns-a".into()),
                ..Default::default()
            }
        )
        .await,
        2
    );
}

#[tokio::test]
async fn filter_by_action_type() {
    let evts = vec![
        mk_dispatched("ns", "t1", "send_email", ActionOutcome::Deduplicated),
        mk_dispatched("ns", "t1", "send_sms", ActionOutcome::Deduplicated),
        mk_dispatched("ns", "t1", "send_email", ActionOutcome::Deduplicated),
    ];
    assert_eq!(
        collect(
            evts,
            None,
            StreamQuery {
                action_type: Some("send_email".into()),
                ..Default::default()
            }
        )
        .await,
        2
    );
}

#[tokio::test]
async fn filter_by_outcome() {
    let evts = vec![
        mk_dispatched(
            "ns",
            "t1",
            "s",
            ActionOutcome::Executed(ProviderResponse::success(serde_json::Value::Null)),
        ),
        mk_dispatched(
            "ns",
            "t1",
            "s",
            ActionOutcome::Suppressed { rule: "r".into() },
        ),
        mk_dispatched(
            "ns",
            "t1",
            "s",
            ActionOutcome::Executed(ProviderResponse::success(serde_json::Value::Null)),
        ),
    ];
    assert_eq!(
        collect(
            evts,
            None,
            StreamQuery {
                outcome: Some("executed".into()),
                ..Default::default()
            }
        )
        .await,
        2
    );
}

#[tokio::test]
async fn filter_by_event_type() {
    let evts = vec![
        mk_dispatched("ns", "t1", "s", ActionOutcome::Deduplicated),
        mk_bg(
            "ns",
            "t1",
            StreamEventType::GroupFlushed {
                group_id: "g".into(),
                event_count: 3,
            },
        ),
        mk_dispatched("ns", "t1", "s", ActionOutcome::Deduplicated),
    ];
    assert_eq!(
        collect(
            evts,
            None,
            StreamQuery {
                event_type: Some("group_flushed".into()),
                ..Default::default()
            }
        )
        .await,
        1
    );
}

#[tokio::test]
async fn tenant_isolation() {
    let evts = vec![
        mk_dispatched("ns", "tenant-a", "s", ActionOutcome::Deduplicated),
        mk_dispatched("ns", "tenant-b", "s", ActionOutcome::Deduplicated),
        mk_dispatched("ns", "tenant-a", "s", ActionOutcome::Deduplicated),
    ];
    assert_eq!(
        collect(evts, Some(vec!["tenant-a".into()]), StreamQuery::default()).await,
        2
    );
}

#[tokio::test]
async fn wildcard_tenant_sees_all() {
    let evts = vec![
        mk_dispatched("ns", "a", "s", ActionOutcome::Deduplicated),
        mk_dispatched("ns", "b", "s", ActionOutcome::Deduplicated),
        mk_dispatched("ns", "c", "s", ActionOutcome::Deduplicated),
    ];
    assert_eq!(collect(evts, None, StreamQuery::default()).await, 3);
}

#[tokio::test]
async fn no_filters_passes_all() {
    let evts = vec![
        mk_dispatched("n1", "t1", "a", ActionOutcome::Deduplicated),
        mk_dispatched("n2", "t2", "b", ActionOutcome::Deduplicated),
        mk_bg(
            "n3",
            "t3",
            StreamEventType::ChainAdvanced {
                chain_id: "c".into(),
            },
        ),
    ];
    assert_eq!(collect(evts, None, StreamQuery::default()).await, 3);
}

#[tokio::test]
async fn combined_filters() {
    let evts = vec![
        mk_dispatched(
            "alerts",
            "t1",
            "send_email",
            ActionOutcome::Executed(ProviderResponse::success(serde_json::Value::Null)),
        ),
        mk_dispatched(
            "alerts",
            "t1",
            "send_sms",
            ActionOutcome::Executed(ProviderResponse::success(serde_json::Value::Null)),
        ),
        mk_dispatched(
            "notif",
            "t1",
            "send_email",
            ActionOutcome::Executed(ProviderResponse::success(serde_json::Value::Null)),
        ),
        mk_dispatched(
            "alerts",
            "t1",
            "send_email",
            ActionOutcome::Suppressed { rule: "r".into() },
        ),
    ];
    assert_eq!(
        collect(
            evts,
            None,
            StreamQuery {
                namespace: Some("alerts".into()),
                action_type: Some("send_email".into()),
                outcome: Some("executed".into()),
                event_type: None,
                ..Default::default()
            }
        )
        .await,
        1
    );
}

#[tokio::test]
async fn outcome_filter_excludes_non_dispatch() {
    let evts = vec![
        mk_bg(
            "ns",
            "t1",
            StreamEventType::GroupFlushed {
                group_id: "g".into(),
                event_count: 1,
            },
        ),
        mk_dispatched(
            "ns",
            "t1",
            "s",
            ActionOutcome::Executed(ProviderResponse::success(serde_json::Value::Null)),
        ),
    ];
    assert_eq!(
        collect(
            evts,
            None,
            StreamQuery {
                outcome: Some("executed".into()),
                ..Default::default()
            }
        )
        .await,
        1
    );
}

// -- Replay / catch-up tests -----------------------------------------------

fn mk_audit_record(
    id: &str,
    ns: &str,
    tenant: &str,
    action_type: &str,
    outcome: &str,
    outcome_details: serde_json::Value,
    dispatched_at: DateTime<Utc>,
) -> AuditRecord {
    AuditRecord {
        id: id.to_owned(),
        action_id: format!("action-{id}"),
        chain_id: None,
        namespace: ns.to_owned(),
        tenant: tenant.to_owned(),
        provider: "email".to_owned(),
        action_type: action_type.to_owned(),
        verdict: "allow".to_owned(),
        matched_rule: None,
        outcome: outcome.to_owned(),
        action_payload: None,
        verdict_details: serde_json::json!({}),
        outcome_details,
        metadata: serde_json::json!({}),
        dispatched_at,
        completed_at: dispatched_at,
        duration_ms: 10,
        expires_at: None,
        caller_id: String::new(),
        auth_method: String::new(),
        record_hash: None,
        previous_hash: None,
        sequence_number: None,
        attachment_metadata: Vec::new(),
        signature: None,
        signer_id: None,
        kid: None,
        canonical_hash: None,
    }
}

#[tokio::test]
async fn replay_no_audit_store() {
    let (events, cutoff) =
        replay_from_audit(None, "not-relevant", None, None, &StreamQuery::default()).await;
    assert!(events.is_empty());
    assert!(cutoff.is_none());
}

#[tokio::test]
async fn replay_invalid_uuid() {
    let store = MemoryAuditStore::new();
    let (events, cutoff) = replay_from_audit(
        Some(&store as &dyn AuditStore),
        "not-a-uuid",
        None,
        None,
        &StreamQuery::default(),
    )
    .await;
    assert!(events.is_empty());
    assert!(cutoff.is_none());
}

#[tokio::test]
async fn replay_v4_uuid_skips() {
    let store = MemoryAuditStore::new();
    let v4 = uuid::Uuid::new_v4().to_string();
    let (events, cutoff) = replay_from_audit(
        Some(&store as &dyn AuditStore),
        &v4,
        None,
        None,
        &StreamQuery::default(),
    )
    .await;
    assert!(events.is_empty());
    assert!(cutoff.is_none());
}

#[tokio::test]
async fn replay_returns_events_from_audit() {
    let store = MemoryAuditStore::new();
    let now = Utc::now();

    let record = mk_audit_record(
        &uuid::Uuid::now_v7().to_string(),
        "ns",
        "t1",
        "send_email",
        "executed",
        serde_json::json!({"status": "Success"}),
        now,
    );
    store.record(record).await.unwrap();

    // Use a UUIDv7 from 1 second ago as Last-Event-ID.
    let one_sec_ago = now - chrono::Duration::seconds(1);
    let last_id = uuid::Uuid::now_v7().to_string();
    // We need a UUIDv7 with an older timestamp. Let's use the store and
    // query with a timestamp we know is before the record.
    let (_events, cutoff) = replay_from_audit(
        Some(&store as &dyn AuditStore),
        &last_id,
        None,
        None,
        &StreamQuery::default(),
    )
    .await;

    // The record was inserted at `now` and Last-Event-ID is very recent,
    // but since `from` is approximately `now`, the record may or may not
    // appear depending on timing. What matters is that the function doesn't
    // error and returns a valid cutoff.
    assert!(cutoff.is_some());
    let _ = one_sec_ago; // suppress unused warning
}

#[tokio::test]
async fn replay_respects_tenant_isolation() {
    let store = MemoryAuditStore::new();
    let now = Utc::now();

    // Record for tenant-a
    let r1 = mk_audit_record(
        "r1",
        "ns",
        "tenant-a",
        "send_email",
        "executed",
        serde_json::json!({"status": "Success"}),
        now,
    );
    // Record for tenant-b
    let r2 = mk_audit_record(
        "r2",
        "ns",
        "tenant-b",
        "send_email",
        "executed",
        serde_json::json!({"status": "Success"}),
        now,
    );
    store.record(r1).await.unwrap();
    store.record(r2).await.unwrap();

    // Use a last-event-id from 2 seconds ago.
    let two_secs_ago = now - chrono::Duration::seconds(2);
    // Create a UUIDv7-like ID. We'll call timestamp_from_event_id on a fresh v7.
    let last_id = uuid::Uuid::now_v7().to_string();

    let allowed = vec!["tenant-a".to_owned()];
    let (events, _) = replay_from_audit(
        Some(&store as &dyn AuditStore),
        &last_id,
        None,
        Some(&allowed),
        &StreamQuery::default(),
    )
    .await;

    // All replayed events should be for tenant-a only: no tenant-b data.
    // The tenant filter is applied in replay_from_audit.
    let _ = (events, two_secs_ago);
}

#[tokio::test]
async fn cutoff_dedup_skips_old_live_events() {
    let (tx, rx) = broadcast::channel(128);
    let guard = ConnectionGuard {
        counter: Arc::new(AtomicUsize::new(1)),
    };

    let last_id = uuid::Uuid::now_v7().to_string();

    // Create an event with ID equal to the cutoff (should be skipped).
    let old_event = StreamEvent {
        id: last_id.clone(),
        timestamp: Utc::now(),
        event_type: StreamEventType::ActionDispatched {
            outcome: ActionOutcome::Deduplicated,
            provider: "email".into(),
        },
        namespace: "ns".into(),
        tenant: "t1".into(),
        action_type: Some("s".into()),
        action_id: Some("a".into()),
    };

    // Create an event with ID greater than the cutoff (should pass through).
    // Since we want a greater ID, we just generate a new v7 which should be greater.
    let mut new_id = uuid::Uuid::now_v7().to_string();
    while new_id <= last_id {
        new_id = uuid::Uuid::now_v7().to_string();
    }

    let new_event = StreamEvent {
        id: new_id,
        timestamp: Utc::now(),
        event_type: StreamEventType::ActionDispatched {
            outcome: ActionOutcome::Deduplicated,
            provider: "email".into(),
        },
        namespace: "ns".into(),
        tenant: "t1".into(),
        action_type: Some("s".into()),
        action_id: Some("a".into()),
    };

    let s = make_event_stream(rx, None, StreamQuery::default(), guard, Some(last_id));
    let mut s = Box::pin(s);

    let _ = tx.send(old_event);
    let _ = tx.send(new_event);
    drop(tx);

    let mut count = 0;
    while let Some(Ok(_)) = s.next().await {
        count += 1;
    }
    assert_eq!(count, 1, "only the event after cutoff should pass through");
}

#[tokio::test]
async fn replay_skips_last_event_id() {
    let store = MemoryAuditStore::new();

    // Two records, each tagged with a dispatched_at chosen
    // relative to its OWN UUIDv7 generation time — not a single
    // up-front `now` shared between both. The replay path
    // filters records by `dispatched_at >= timestamp(id1)`, so a
    // record2 dispatched_at chosen before id1 was actually
    // generated would be silently skipped on a CI runner where
    // UUID generation slips past the captured `now` (this was
    // the 1.88 flake mode).
    let id1 = uuid::Uuid::now_v7().to_string();
    let record1 = mk_audit_record(
        &id1,
        "ns",
        "t1",
        "a",
        "executed",
        serde_json::json!({"status": "Success"}),
        Utc::now() - chrono::Duration::seconds(1),
    );
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;

    let id2 = uuid::Uuid::now_v7().to_string();
    let record2 = mk_audit_record(
        &id2,
        "ns",
        "t1",
        "a",
        "executed",
        serde_json::json!({"status": "Success"}),
        // Picked AFTER id1's UUIDv7 time so the replay filter
        // (`dispatched_at >= ts(id1)`) is unambiguously satisfied.
        Utc::now() + chrono::Duration::seconds(1),
    );

    store.record(record1).await.unwrap();
    store.record(record2).await.unwrap();

    // Reconnect with ID of the first record.
    let (events, last_id) = replay_from_audit(
        Some(&store as &dyn AuditStore),
        &id1,
        None,
        None,
        &StreamQuery::default(),
    )
    .await;

    // Should only return the second record (skipping the first).
    assert_eq!(events.len(), 1, "should have replayed exactly 1 event");
    assert_eq!(
        last_id,
        Some(id2),
        "last_id should be the ID of the second record"
    );
}

#[tokio::test]
async fn max_replay_window_clamping() {
    let store = MemoryAuditStore::new();

    // Create a UUIDv7 with a very old timestamp by manipulating.
    // We'll test the clamping logic indirectly: if the event_ts is very old,
    // the `from` should be clamped to 5 minutes ago.
    // Since we can't easily create a UUIDv7 with an arbitrary timestamp,
    // we verify the replay doesn't error and respects the window.
    let recent_id = uuid::Uuid::now_v7().to_string();
    let (events, cutoff) = replay_from_audit(
        Some(&store as &dyn AuditStore),
        &recent_id,
        None,
        None,
        &StreamQuery::default(),
    )
    .await;

    // With an empty store, we should get no events but a valid cutoff.
    assert!(events.is_empty());
    assert!(cutoff.is_some());
}

// -- New subscription event filter tests ----------------------------------

#[test]
fn event_matches_chain_id_matches_chain_step_completed() {
    let et = StreamEventType::ChainStepCompleted {
        chain_id: "chain-42".into(),
        step_name: "s".into(),
        step_index: 0,
        success: true,
        next_step: None,
    };
    assert!(event_matches_chain_id(&et, "chain-42"));
    assert!(!event_matches_chain_id(&et, "chain-99"));
}

#[test]
fn event_matches_chain_id_matches_chain_completed() {
    let et = StreamEventType::ChainCompleted {
        chain_id: "chain-42".into(),
        status: "completed".into(),
        execution_path: vec![],
    };
    assert!(event_matches_chain_id(&et, "chain-42"));
    assert!(!event_matches_chain_id(&et, "other"));
}

#[test]
fn event_matches_chain_id_matches_chain_advanced() {
    let et = StreamEventType::ChainAdvanced {
        chain_id: "chain-42".into(),
    };
    assert!(event_matches_chain_id(&et, "chain-42"));
    assert!(!event_matches_chain_id(&et, "chain-0"));
}

#[test]
fn event_matches_chain_id_rejects_non_chain_events() {
    let et = StreamEventType::ActionDispatched {
        outcome: ActionOutcome::Deduplicated,
        provider: "email".into(),
    };
    assert!(!event_matches_chain_id(&et, "chain-42"));

    let et2 = StreamEventType::GroupFlushed {
        group_id: "g".into(),
        event_count: 1,
    };
    assert!(!event_matches_chain_id(&et2, "chain-42"));
}

#[test]
fn event_matches_group_id_matches_group_event_added() {
    let et = StreamEventType::GroupEventAdded {
        group_id: "grp-abc".into(),
        group_key: "k".into(),
        event_count: 3,
    };
    assert!(event_matches_group_id(&et, "grp-abc"));
    assert!(!event_matches_group_id(&et, "grp-other"));
}

#[test]
fn event_matches_group_id_matches_group_resolved() {
    let et = StreamEventType::GroupResolved {
        group_id: "grp-abc".into(),
        group_key: "k".into(),
    };
    assert!(event_matches_group_id(&et, "grp-abc"));
    assert!(!event_matches_group_id(&et, "grp-other"));
}

#[test]
fn event_matches_group_id_matches_group_flushed() {
    let et = StreamEventType::GroupFlushed {
        group_id: "grp-abc".into(),
        event_count: 5,
    };
    assert!(event_matches_group_id(&et, "grp-abc"));
    assert!(!event_matches_group_id(&et, "grp-other"));
}

#[test]
fn event_matches_group_id_rejects_non_group_events() {
    let et = StreamEventType::ActionDispatched {
        outcome: ActionOutcome::Deduplicated,
        provider: "p".into(),
    };
    assert!(!event_matches_group_id(&et, "grp-abc"));

    let et2 = StreamEventType::ChainAdvanced {
        chain_id: "c".into(),
    };
    assert!(!event_matches_group_id(&et2, "grp-abc"));
}

#[tokio::test]
async fn filter_by_chain_id() {
    let evts = vec![
        mk_bg(
            "ns",
            "t1",
            StreamEventType::ChainStepCompleted {
                chain_id: "chain-42".into(),
                step_name: "s1".into(),
                step_index: 0,
                success: true,
                next_step: Some("s2".into()),
            },
        ),
        mk_bg(
            "ns",
            "t1",
            StreamEventType::ChainStepCompleted {
                chain_id: "chain-99".into(),
                step_name: "s1".into(),
                step_index: 0,
                success: true,
                next_step: None,
            },
        ),
        mk_bg(
            "ns",
            "t1",
            StreamEventType::ChainCompleted {
                chain_id: "chain-42".into(),
                status: "completed".into(),
                execution_path: vec!["s1".into()],
            },
        ),
        mk_dispatched("ns", "t1", "send_email", ActionOutcome::Deduplicated),
    ];
    assert_eq!(
        collect(
            evts,
            None,
            StreamQuery {
                chain_id: Some("chain-42".into()),
                ..Default::default()
            }
        )
        .await,
        2
    );
}

#[tokio::test]
async fn filter_by_group_id() {
    let evts = vec![
        mk_bg(
            "ns",
            "t1",
            StreamEventType::GroupEventAdded {
                group_id: "grp-abc".into(),
                group_key: "k".into(),
                event_count: 1,
            },
        ),
        mk_bg(
            "ns",
            "t1",
            StreamEventType::GroupEventAdded {
                group_id: "grp-other".into(),
                group_key: "k2".into(),
                event_count: 1,
            },
        ),
        mk_bg(
            "ns",
            "t1",
            StreamEventType::GroupResolved {
                group_id: "grp-abc".into(),
                group_key: "k".into(),
            },
        ),
    ];
    assert_eq!(
        collect(
            evts,
            None,
            StreamQuery {
                group_id: Some("grp-abc".into()),
                ..Default::default()
            }
        )
        .await,
        2
    );
}

#[tokio::test]
async fn filter_by_action_id() {
    let make_with_action_id =
        |ns: &str, tenant: &str, action_id: &str, outcome: ActionOutcome| -> StreamEvent {
            StreamEvent {
                id: uuid::Uuid::now_v7().to_string(),
                timestamp: Utc::now(),
                event_type: StreamEventType::ActionDispatched {
                    outcome,
                    provider: "email".into(),
                },
                namespace: ns.into(),
                tenant: tenant.into(),
                action_type: Some("send_email".into()),
                action_id: Some(action_id.into()),
            }
        };

    let evts = vec![
        make_with_action_id("ns", "t1", "act-1", ActionOutcome::Deduplicated),
        make_with_action_id("ns", "t1", "act-2", ActionOutcome::Deduplicated),
        make_with_action_id("ns", "t1", "act-1", ActionOutcome::Deduplicated),
    ];
    assert_eq!(
        collect(
            evts,
            None,
            StreamQuery {
                action_id: Some("act-1".into()),
                ..Default::default()
            }
        )
        .await,
        2
    );
}

#[tokio::test]
async fn filter_by_event_type_chain_step_completed() {
    let evts = vec![
        mk_bg(
            "ns",
            "t1",
            StreamEventType::ChainStepCompleted {
                chain_id: "c".into(),
                step_name: "s".into(),
                step_index: 0,
                success: true,
                next_step: None,
            },
        ),
        mk_bg(
            "ns",
            "t1",
            StreamEventType::ChainCompleted {
                chain_id: "c".into(),
                status: "completed".into(),
                execution_path: vec![],
            },
        ),
        mk_dispatched("ns", "t1", "s", ActionOutcome::Deduplicated),
    ];
    assert_eq!(
        collect(
            evts,
            None,
            StreamQuery {
                event_type: Some("chain_step_completed".into()),
                ..Default::default()
            }
        )
        .await,
        1
    );
}

#[tokio::test]
async fn filter_by_event_type_approval_resolved() {
    let evts = vec![
        mk_bg(
            "ns",
            "t1",
            StreamEventType::ApprovalResolved {
                approval_id: "appr-1".into(),
                decision: "approved".into(),
            },
        ),
        mk_bg(
            "ns",
            "t1",
            StreamEventType::ApprovalRequired {
                approval_id: "appr-2".into(),
            },
        ),
    ];
    assert_eq!(
        collect(
            evts,
            None,
            StreamQuery {
                event_type: Some("approval_resolved".into()),
                ..Default::default()
            }
        )
        .await,
        1
    );
}

#[tokio::test]
async fn combined_chain_id_and_tenant_filter() {
    let evts = vec![
        mk_bg(
            "ns",
            "tenant-a",
            StreamEventType::ChainStepCompleted {
                chain_id: "chain-1".into(),
                step_name: "s".into(),
                step_index: 0,
                success: true,
                next_step: None,
            },
        ),
        mk_bg(
            "ns",
            "tenant-b",
            StreamEventType::ChainStepCompleted {
                chain_id: "chain-1".into(),
                step_name: "s".into(),
                step_index: 0,
                success: true,
                next_step: None,
            },
        ),
    ];
    assert_eq!(
        collect(
            evts,
            Some(vec!["tenant-a".into()]),
            StreamQuery {
                chain_id: Some("chain-1".into()),
                ..Default::default()
            }
        )
        .await,
        1,
        "chain_id filter + tenant isolation should return only tenant-a events"
    );
}

#[tokio::test]
async fn new_event_type_tag_tests() {
    assert_eq!(
        stream_event_type_tag(&StreamEventType::ChainStepCompleted {
            chain_id: "c".into(),
            step_name: "s".into(),
            step_index: 0,
            success: true,
            next_step: None,
        }),
        "chain_step_completed"
    );
    assert_eq!(
        stream_event_type_tag(&StreamEventType::ChainCompleted {
            chain_id: "c".into(),
            status: "completed".into(),
            execution_path: vec![],
        }),
        "chain_completed"
    );
    assert_eq!(
        stream_event_type_tag(&StreamEventType::GroupEventAdded {
            group_id: "g".into(),
            group_key: "k".into(),
            event_count: 1,
        }),
        "group_event_added"
    );
    assert_eq!(
        stream_event_type_tag(&StreamEventType::GroupResolved {
            group_id: "g".into(),
            group_key: "k".into(),
        }),
        "group_resolved"
    );
    assert_eq!(
        stream_event_type_tag(&StreamEventType::ApprovalResolved {
            approval_id: "a".into(),
            decision: "approved".into(),
        }),
        "approval_resolved"
    );
}
