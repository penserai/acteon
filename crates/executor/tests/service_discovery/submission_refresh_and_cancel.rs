use super::*;

#[tokio::test]
async fn peer_input_continuation_requires_a_new_bound_task_snapshot() {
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
    adapter.outcome.store(23, Ordering::SeqCst);
    let receipt = transport
        .continue_task(
            &f.registry,
            "responder",
            "notify",
            &f.parent,
            &permits("caller"),
            PeerContinuationInput {
                submission_id: accepted.submission_id,
                response: &TaskMessage::text("input-response", TaskRole::User, "payments"),
            },
        )
        .await
        .unwrap();
    assert!(matches!(receipt.status, PeerContinuationStatus::Uncertain));
    assert_eq!(adapter.continuation_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn concurrent_peer_input_continuation_has_one_delivery_claim() {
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
    let response = TaskMessage::text("input-response", TaskRole::User, "payments");
    let parent_permits = permits("caller");
    let continue_once = || {
        transport.continue_task(
            &f.registry,
            "responder",
            "notify",
            &f.parent,
            &parent_permits,
            PeerContinuationInput {
                submission_id: accepted.submission_id,
                response: &response,
            },
        )
    };
    let (first, second) = tokio::join!(continue_once(), continue_once());
    let first = first.unwrap();
    let second = second.unwrap();
    assert_eq!(first.continuation_id, second.continuation_id);
    assert!(matches!(
        &first.status,
        PeerContinuationStatus::Accepted { .. } | PeerContinuationStatus::Uncertain
    ));
    assert!(matches!(
        &second.status,
        PeerContinuationStatus::Accepted { .. } | PeerContinuationStatus::Uncertain
    ));
    assert!(
        matches!(&first.status, PeerContinuationStatus::Accepted { .. })
            || matches!(&second.status, PeerContinuationStatus::Accepted { .. })
    );
    assert_eq!(adapter.continuation_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn definitive_peer_input_rejection_is_durable() {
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
    adapter.outcome.store(22, Ordering::SeqCst);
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
        assert!(matches!(
            receipt.status,
            PeerContinuationStatus::Rejected { ref code }
                if code == "remote_input_denied"
        ));
    }
    assert_eq!(adapter.continuation_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn durable_peer_submission_sends_once_and_conflicts_on_changed_input() {
    let f = Fixture::new().await;
    let adapter = Arc::new(TransportAdapter::new(
        &f.binding,
        PeerSubmissionCapability::AtMostOnce,
        0,
    ));
    let transport = peer_transport(&f, adapter.clone());
    let receipt = transport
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
    assert!(matches!(receipt.status, PeerSendStatus::Accepted { .. }));
    let replay = transport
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
    assert_eq!(replay.submission_id, receipt.submission_id);
    assert_eq!(adapter.calls.load(Ordering::SeqCst), 1);
    let observed = transport
        .observe(
            &f.registry,
            "responder",
            "notify",
            &f.parent,
            &permits("caller"),
            &peer_message("diagnose"),
        )
        .await
        .unwrap();
    assert_eq!(observed.submission_id, receipt.submission_id);
    assert_eq!(adapter.calls.load(Ordering::SeqCst), 1);
    assert!(matches!(
        transport
            .submit(
                &f.registry,
                "responder",
                "notify",
                &f.parent,
                &permits("caller"),
                &peer_message("changed")
            )
            .await,
        Err(PeerTransportError::Conflict)
    ));
    let key = StateKey::new(
        "city",
        "tenant",
        KeyKind::Custom(acteon_executor::delegation::transport::PEER_SEND_KIND.into()),
        receipt.submission_id.to_string(),
    );
    let mut corrupted: serde_json::Value =
        serde_json::from_str(&f.store.get(&key).await.unwrap().unwrap()).unwrap();
    corrupted["state"]["task"]["tenant"] = "other".into();
    f.store
        .set(&key, &corrupted.to_string(), None)
        .await
        .unwrap();
    assert!(matches!(
        transport
            .submit(
                &f.registry,
                "responder",
                "notify",
                &f.parent,
                &permits("caller"),
                &peer_message("diagnose")
            )
            .await,
        Err(PeerTransportError::Conflict)
    ));
}

#[tokio::test]
async fn remote_task_refresh_rechecks_authority_and_journals_forward_progress() {
    let f = Fixture::new().await;
    let adapter = Arc::new(TransportAdapter::new(
        &f.binding,
        PeerSubmissionCapability::AtMostOnce,
        0,
    ));
    let transport = peer_transport(&f, adapter.clone());
    let receipt = transport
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
    adapter.outcome.store(5, Ordering::SeqCst);
    let refreshed = refresh_peer(&f, &transport, receipt.submission_id).await;
    assert!(matches!(
        refreshed.status,
        PeerSendStatus::Accepted { task, .. } if task.status.state == TaskState::Working
    ));
    assert_eq!(adapter.calls.load(Ordering::SeqCst), 1);
    assert_eq!(adapter.observation_calls.load(Ordering::SeqCst), 1);

    adapter.outcome.store(13, Ordering::SeqCst);
    let recovered_transport = peer_transport(&f, adapter.clone());
    let unchanged = refresh_peer(&f, &recovered_transport, receipt.submission_id).await;
    assert!(matches!(
        unchanged.status,
        PeerSendStatus::Accepted { task, .. } if task.status.state == TaskState::Working
    ));
    assert_eq!(adapter.observation_calls.load(Ordering::SeqCst), 2);

    adapter.outcome.store(6, Ordering::SeqCst);
    let terminal = refresh_peer(&f, &recovered_transport, receipt.submission_id).await;
    assert!(matches!(
        terminal.status,
        PeerSendStatus::Accepted { task, .. } if task.status.state == TaskState::Completed
    ));
    let terminal_again = refresh_peer(&f, &recovered_transport, receipt.submission_id).await;
    assert!(matches!(
        terminal_again.status,
        PeerSendStatus::Accepted { task, .. } if task.status.state == TaskState::Completed
    ));
    assert_eq!(adapter.observation_calls.load(Ordering::SeqCst), 3);

    assert!(matches!(
        recovered_transport
            .refresh_task(
                &f.registry,
                "responder",
                "notify",
                &f.parent,
                &permits("caller"),
                uuid::Uuid::new_v4(),
            )
            .await,
        Err(PeerTransportError::Conflict)
    ));
    f.retire().await;
    assert!(matches!(
        recovered_transport
            .refresh_task(
                &f.registry,
                "responder",
                "notify",
                &f.parent,
                &permits("caller"),
                receipt.submission_id,
            )
            .await,
        Err(PeerTransportError::Refused)
    ));
    assert_eq!(adapter.observation_calls.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn schema_one_peer_record_without_cursor_migrates_on_refresh() {
    let f = Fixture::new().await;
    let adapter = Arc::new(TransportAdapter::new(
        &f.binding,
        PeerSubmissionCapability::AtMostOnce,
        0,
    ));
    let transport = peer_transport(&f, adapter.clone());
    let receipt = transport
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
    let key = StateKey::new(
        "city",
        "tenant",
        KeyKind::Custom("governed_peer_send".into()),
        receipt.submission_id.to_string(),
    );
    let mut legacy: serde_json::Value =
        serde_json::from_str(&f.store.get(&key).await.unwrap().unwrap()).unwrap();
    legacy["schema"] = serde_json::json!(1);
    legacy["state"]
        .as_object_mut()
        .unwrap()
        .remove("progress_cursor");
    f.store
        .set(&key, &serde_json::to_string(&legacy).unwrap(), None)
        .await
        .unwrap();

    adapter.outcome.store(14, Ordering::SeqCst);
    let recovered = peer_transport(&f, adapter.clone())
        .refresh_task(
            &f.registry,
            "responder",
            "notify",
            &f.parent,
            &permits("caller"),
            receipt.submission_id,
        )
        .await
        .unwrap();
    assert!(matches!(
        recovered.status,
        PeerSendStatus::Accepted { task, .. } if task.status.state == TaskState::Working
    ));
    let migrated: serde_json::Value =
        serde_json::from_str(&f.store.get(&key).await.unwrap().unwrap()).unwrap();
    assert_eq!(migrated["schema"], 2);
    assert_eq!(migrated["state"]["progress_cursor"], "\"cursor-2\"");
}

#[tokio::test]
async fn remote_task_refresh_rejects_identity_substitution_without_overwriting_snapshot() {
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
    adapter.outcome.store(7, Ordering::SeqCst);
    assert!(matches!(
        transport
            .refresh_task(
                &f.registry,
                "responder",
                "notify",
                &f.parent,
                &permits("caller"),
                accepted.submission_id,
            )
            .await,
        Err(PeerTransportError::Unavailable)
    ));
    adapter.outcome.store(0, Ordering::SeqCst);
    let retained = transport
        .refresh_task(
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
        retained.status,
        PeerSendStatus::Accepted { task, .. }
            if task.id == "remote-task" && task.status.state == TaskState::Submitted
    ));
}

#[tokio::test]
async fn remote_cancel_is_durable_at_most_once_and_projects_terminal_task() {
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
    adapter.outcome.store(8, Ordering::SeqCst);
    let canceled = transport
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
    assert_eq!(
        canceled.cancellation_id,
        uuid::Uuid::new_v5(&accepted.submission_id, b"acteon.peer-cancel.v1")
    );
    assert!(matches!(
        canceled.status,
        PeerCancelStatus::Reconciled { task } if task.status.state == TaskState::Canceled
    ));
    let replay = transport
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
    assert!(matches!(replay.status, PeerCancelStatus::Reconciled { .. }));
    assert_eq!(adapter.cancellation_calls.load(Ordering::SeqCst), 1);
    let projected = transport
        .refresh_task(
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
        projected.status,
        PeerSendStatus::Accepted { task, .. } if task.status.state == TaskState::Canceled
    ));
    assert_eq!(adapter.observation_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn concurrent_remote_cancel_claims_exactly_one_delivery() {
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
    adapter.outcome.store(12, Ordering::SeqCst);
    let parent_permits = permits("caller");
    let cancel = || {
        transport.cancel_task(
            &f.registry,
            "responder",
            "notify",
            &f.parent,
            &parent_permits,
            accepted.submission_id,
        )
    };
    let (first, second) = tokio::join!(cancel(), cancel());
    assert!(matches!(first.unwrap().status, PeerCancelStatus::Uncertain));
    assert!(matches!(
        second.unwrap().status,
        PeerCancelStatus::Uncertain
    ));
    assert_eq!(adapter.cancellation_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn ambiguous_remote_cancel_is_never_resent_and_rechecks_current_authority() {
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
    adapter.outcome.store(9, Ordering::SeqCst);
    let parent_permits = permits("caller");
    let cancel = || {
        transport.cancel_task(
            &f.registry,
            "responder",
            "notify",
            &f.parent,
            &parent_permits,
            accepted.submission_id,
        )
    };
    assert!(matches!(
        cancel().await.unwrap().status,
        PeerCancelStatus::Uncertain
    ));
    assert!(matches!(
        cancel().await.unwrap().status,
        PeerCancelStatus::Uncertain
    ));
    adapter.outcome.store(5, Ordering::SeqCst);
    assert!(matches!(
        cancel().await.unwrap().status,
        PeerCancelStatus::Uncertain
    ));
    adapter.outcome.store(6, Ordering::SeqCst);
    assert!(matches!(
        cancel().await.unwrap().status,
        PeerCancelStatus::Reconciled { task } if task.status.state == TaskState::Completed
    ));
    assert_eq!(adapter.cancellation_calls.load(Ordering::SeqCst), 1);
    assert_eq!(adapter.observation_calls.load(Ordering::SeqCst), 3);
    f.retire().await;
    assert!(matches!(
        transport
            .cancel_task(
                &f.registry,
                "responder",
                "notify",
                &f.parent,
                &permits("caller"),
                accepted.submission_id,
            )
            .await,
        Err(PeerTransportError::Refused)
    ));
    assert_eq!(adapter.cancellation_calls.load(Ordering::SeqCst), 1);
}
