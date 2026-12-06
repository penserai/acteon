use super::push::*;
use super::rpc::*;
use super::stream::*;
use super::*;
use acteon_core::{Artifact, TaskPart, TaskRole};
use acteon_state_memory::MemoryStateStore;
use serde_json::json;
use std::sync::Arc;

fn engine() -> TaskEngine {
    TaskEngine::new(Arc::new(MemoryStateStore::new()))
}

fn scope() -> TaskScope {
    TaskScope::new("agents", "demo")
}

fn user_message(text: &str) -> TaskMessage {
    TaskMessage::text(uuid::Uuid::now_v7().to_string(), TaskRole::User, text)
}

/// Mint a task via `message/send` and return its id.
async fn seed_task(e: &TaskEngine) -> String {
    method_message_send(
        e,
        &scope(),
        MessageSendParams {
            message: user_message("seed"),
        },
    )
    .await
    .unwrap()
    .id
}

#[tokio::test]
async fn v1_task_stream_emits_official_frames_and_closes_at_terminal_state() {
    let (tx, _) = broadcast::channel(16);
    let e = TaskEngine::new(Arc::new(MemoryStateStore::new())).with_stream_tx(tx.clone());
    let task_id = seed_task(&e).await;
    let task = e.get_task(&scope(), &task_id).await.unwrap().unwrap();
    let rx = tx.subscribe();
    let registry = super::super::stream::ConnectionRegistry::new(1);
    let guard = registry.try_acquire("agents:demo").await.unwrap();
    let initial_task = project_v1_task(&task).unwrap();
    let stream = make_v1_task_stream(
        rx,
        e.clone(),
        scope(),
        V1TaskStreamSeed {
            task_id: task.id,
            initial_task,
            request_id: json!(41),
            close_on_interrupt: false,
        },
        guard,
    );
    let response = Sse::new(stream).into_response();
    let transition_engine = e.clone();
    let transition_task_id = task_id.clone();
    let transitions = tokio::spawn(async move {
        tokio::task::yield_now().await;
        transition_engine
            .transition_task(&scope(), &transition_task_id, TaskState::Working, None)
            .await
            .unwrap();
        transition_engine
            .transition_task(
                &scope(),
                &transition_task_id,
                TaskState::InputRequired,
                None,
            )
            .await
            .unwrap();
        transition_engine
            .transition_task(&scope(), &transition_task_id, TaskState::Working, None)
            .await
            .unwrap();
        transition_engine
            .transition_task(&scope(), &transition_task_id, TaskState::Completed, None)
            .await
            .unwrap();
    });
    let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap();
    transitions.await.unwrap();
    let body = String::from_utf8(body.to_vec()).unwrap();
    assert!(body.contains("\"id\":41"));
    assert!(body.contains("\"task\""));
    assert!(body.contains("TASK_STATE_SUBMITTED"));
    assert!(body.contains("\"statusUpdate\""));
    assert!(body.contains("TASK_STATE_WORKING"));
    assert!(body.contains("TASK_STATE_INPUT_REQUIRED"));
    assert!(body.contains("TASK_STATE_COMPLETED"));
    assert!(!body.contains("\"final\""));
}

#[tokio::test]
async fn v1_send_stream_closes_at_an_interrupted_state() {
    let (tx, _) = broadcast::channel(16);
    let e = TaskEngine::new(Arc::new(MemoryStateStore::new())).with_stream_tx(tx.clone());
    let task_id = seed_task(&e).await;
    let task = e.get_task(&scope(), &task_id).await.unwrap().unwrap();
    let initial_task = project_v1_task(&task).unwrap();
    let registry = super::super::stream::ConnectionRegistry::new(1);
    let guard = registry.try_acquire("agents:demo").await.unwrap();
    let stream = make_v1_task_stream(
        tx.subscribe(),
        e.clone(),
        scope(),
        V1TaskStreamSeed {
            task_id: task.id,
            initial_task,
            request_id: json!(42),
            close_on_interrupt: true,
        },
        guard,
    );
    let response = Sse::new(stream).into_response();
    let transition_engine = e.clone();
    let transitions = tokio::spawn(async move {
        tokio::task::yield_now().await;
        transition_engine
            .transition_task(&scope(), &task_id, TaskState::Working, None)
            .await
            .unwrap();
        transition_engine
            .transition_task(&scope(), &task_id, TaskState::InputRequired, None)
            .await
            .unwrap();
    });
    let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap();
    transitions.await.unwrap();
    let body = String::from_utf8(body.to_vec()).unwrap();
    assert!(body.contains("\"id\":42"));
    assert!(body.contains("TASK_STATE_INPUT_REQUIRED"));
    assert!(!body.contains("TASK_STATE_COMPLETED"));
}

#[tokio::test]
async fn v1_send_message_uses_pascal_method_and_protojson_envelope() {
    let e = engine();
    let result = dispatch_method(
        None,
        &e,
        &scope(),
        "SendMessage",
        json!({
            "message": {
                "messageId": "official-client-message-1",
                "role": "ROLE_USER",
                "parts": [{"text": "hello from the official SDK"}]
            },
            "configuration": {"returnImmediately": true}
        }),
        "official-client",
    )
    .await
    .unwrap();

    assert_eq!(result["task"]["status"]["state"], "TASK_STATE_SUBMITTED");
    assert_eq!(result["task"]["history"][0]["role"], "ROLE_USER");
    assert!(
        result.get("id").is_none(),
        "SendMessage must return its oneof wrapper"
    );
    for private in [
        "namespace",
        "tenant",
        "createdAt",
        "updatedAt",
        "lastProgressAt",
        "workingTtlMs",
        "pendingApprovalId",
        "chainId",
        "artifactStreams",
    ] {
        assert!(
            result["task"].get(private).is_none(),
            "leaked internal Task field {private}"
        );
    }
}

#[tokio::test]
async fn v1_send_message_waits_without_return_immediately() {
    let e = engine();
    let task_id = seed_task(&e).await;
    let transition_engine = e.clone();
    let transition_id = task_id.clone();
    let transition = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        transition_engine
            .transition_task(&scope(), &transition_id, TaskState::Working, None)
            .await
            .unwrap();
        transition_engine
            .transition_task(&scope(), &transition_id, TaskState::Completed, None)
            .await
            .unwrap();
    });

    let result = dispatch_method(
        None,
        &e,
        &scope(),
        "SendMessage",
        json!({
            "message": {
                "messageId": "official-client-message-blocking",
                "taskId": task_id,
                "role": "ROLE_USER",
                "parts": [{"text": "continue and wait"}]
            }
        }),
        "official-client",
    )
    .await
    .unwrap();
    transition.await.unwrap();
    assert_eq!(result["task"]["status"]["state"], "TASK_STATE_COMPLETED");
}

#[test]
fn v1_send_message_validates_return_immediately() {
    let error = v1_return_immediately(&json!({
        "configuration": {"returnImmediately": "yes"}
    }))
    .unwrap_err();
    assert_eq!(error.code, INVALID_PARAMS);
    assert!(!v1_return_immediately(&json!({})).unwrap());
    assert!(
        v1_return_immediately(&json!({
            "configuration": {"returnImmediately": true}
        }))
        .unwrap()
    );
}

#[tokio::test]
async fn v1_list_tasks_paginates_with_filter_bound_tokens() {
    let e = engine();
    let first_id = seed_task(&e).await;
    let second_id = seed_task(&e).await;
    e.upsert_artifact(
        &scope(),
        &first_id,
        Artifact::new("result", vec![TaskPart::text("governed result")]),
        false,
    )
    .await
    .unwrap();
    let expected_ids = [first_id, second_id];

    let first_page = dispatch_method(
        None,
        &e,
        &scope(),
        "ListTasks",
        json!({"pageSize": 1, "historyLength": 1}),
        "official-client",
    )
    .await
    .unwrap();

    assert_eq!(first_page["pageSize"], 1);
    assert_eq!(first_page["totalSize"], 2);
    assert_eq!(first_page["tasks"].as_array().unwrap().len(), 1);
    assert_eq!(first_page["tasks"][0]["id"], expected_ids[0]);
    assert_eq!(
        first_page["tasks"][0]["status"]["state"],
        "TASK_STATE_SUBMITTED"
    );
    assert_eq!(first_page["tasks"][0]["history"][0]["role"], "ROLE_USER");
    assert!(first_page["tasks"][0].get("namespace").is_none());
    assert!(first_page["tasks"][0].get("artifacts").is_none());
    let token = first_page["nextPageToken"].as_str().unwrap();
    assert!(!token.is_empty());

    let second_page = dispatch_method(
        None,
        &e,
        &scope(),
        "ListTasks",
        json!({
            "pageSize": 1,
            "pageToken": token,
            "historyLength": 1,
        }),
        "official-client",
    )
    .await
    .unwrap();
    assert_eq!(second_page["tasks"][0]["id"], expected_ids[1]);
    assert_eq!(second_page["totalSize"], 2);
    assert_eq!(second_page["nextPageToken"], "");

    let with_artifacts = dispatch_method(
        None,
        &e,
        &scope(),
        "ListTasks",
        json!({"includeArtifacts": true}),
        "official-client",
    )
    .await
    .unwrap();
    let task_with_artifact = with_artifacts["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|task| task["id"] == expected_ids[0])
        .unwrap();
    assert_eq!(task_with_artifact["artifacts"][0]["artifactId"], "result");

    let mismatch = dispatch_method(
        None,
        &e,
        &scope(),
        "ListTasks",
        json!({
            "pageSize": 1,
            "pageToken": token,
            "historyLength": 0,
        }),
        "official-client",
    )
    .await
    .unwrap_err();
    assert_eq!(mismatch.code, INVALID_PARAMS);
}

#[tokio::test]
async fn v1_list_tasks_rejects_invalid_page_size_and_state() {
    let e = engine();
    for params in [
        json!({"pageSize": 0}),
        json!({"pageSize": 101}),
        json!({"status": "submitted"}),
        json!({"pageToken": "not-a-cursor"}),
        json!({"tenant": "another-tenant"}),
    ] {
        let error = dispatch_method(None, &e, &scope(), "ListTasks", params, "official-client")
            .await
            .unwrap_err();
        assert_eq!(error.code, INVALID_PARAMS);
    }

    let unspecified = dispatch_method(
        None,
        &e,
        &scope(),
        "ListTasks",
        json!({"status": "TASK_STATE_UNSPECIFIED"}),
        "official-client",
    )
    .await
    .unwrap();
    assert_eq!(unspecified["totalSize"], 0);
}

#[tokio::test]
async fn v1_methods_reject_a_tenant_outside_the_selected_interface() {
    let e = engine();
    for method in ["SendMessage", "GetTask", "CancelTask"] {
        let error = dispatch_method(
            None,
            &e,
            &scope(),
            method,
            json!({"tenant": "another-tenant"}),
            "official-client",
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, INVALID_PARAMS);
        assert!(error.message.contains("tenant"));
    }
}

#[tokio::test]
async fn message_send_mints_a_new_task() {
    let e = engine();
    let params = MessageSendParams {
        message: user_message("hello"),
    };
    let task = method_message_send(&e, &scope(), params).await.unwrap();
    assert_eq!(task.status.state, TaskState::Submitted);
    assert_eq!(task.history.len(), 1);
    let got = e.get_task(&scope(), &task.id).await.unwrap().unwrap();
    assert_eq!(got.id, task.id);
    assert_eq!(got.history[0].task_id.as_deref(), Some(task.id.as_str()));
}

#[tokio::test]
async fn message_send_continues_an_existing_task() {
    let e = engine();
    let mut first_message = user_message("first");
    first_message.context_id = Some("context-1".into());
    let first = method_message_send(
        &e,
        &scope(),
        MessageSendParams {
            message: first_message,
        },
    )
    .await
    .unwrap();
    let mut follow = user_message("second");
    follow.task_id = Some(first.id.clone());
    let task = method_message_send(&e, &scope(), MessageSendParams { message: follow })
        .await
        .unwrap();
    assert_eq!(task.id, first.id);
    assert_eq!(task.history.len(), 2);
    assert_eq!(task.history[1].context_id.as_deref(), Some("context-1"));
}

#[tokio::test]
async fn rejected_continuation_does_not_register_inline_push_config() {
    let e = engine();
    let task_id = seed_task(&e).await;
    e.transition_task(&scope(), &task_id, TaskState::Canceled, None)
        .await
        .unwrap();
    let mut message = user_message("too late");
    message.task_id = Some(task_id.clone());
    let error = method_message_send_as_with_push(
        &e,
        &scope(),
        MessageSendParams { message },
        "test",
        Some(super::super::a2a_push::SetPushConfigInput {
            id: Some("must-not-exist".into()),
            url: "https://callbacks.example/a2a".into(),
            token: None,
            token_ref: None,
            authentication: None,
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, INVALID_PARAMS);
    assert!(
        e.get_push_config(&scope(), &task_id, "must-not-exist")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn message_send_resolves_exact_input_challenge() {
    let e = engine();
    let task_id = seed_task(&e).await;
    e.transition_task(&scope(), &task_id, TaskState::Working, None)
        .await
        .unwrap();
    let (_, challenge) = e
        .pause_for_human(
            &scope(),
            &task_id,
            acteon_core::PauseKind::UserInput,
            Some("which region?".into()),
            None,
        )
        .await
        .unwrap();
    let mut response = user_message("us-west-2");
    response.task_id = Some(task_id.clone());
    response
        .metadata
        .insert("acteon.challengeId".into(), json!(challenge.approval_id));

    let task = method_message_send(&e, &scope(), MessageSendParams { message: response })
        .await
        .unwrap();
    assert_eq!(task.status.state, TaskState::Working);
    assert!(task.pending_approval_id.is_none());
    assert_eq!(
        task.history.last().unwrap().parts[0].text.as_deref(),
        Some("us-west-2")
    );
}

#[tokio::test]
async fn message_send_requires_exact_input_challenge_id() {
    let e = engine();
    let task_id = seed_task(&e).await;
    e.transition_task(&scope(), &task_id, TaskState::Working, None)
        .await
        .unwrap();
    e.pause_for_human(
        &scope(),
        &task_id,
        acteon_core::PauseKind::UserInput,
        None,
        None,
    )
    .await
    .unwrap();
    let mut response = user_message("answer");
    response.task_id = Some(task_id);
    let error = method_message_send(&e, &scope(), MessageSendParams { message: response })
        .await
        .unwrap_err();
    assert_eq!(error.code, INVALID_PARAMS);
    assert!(error.message.contains("acteon.challengeId"));
}

#[tokio::test]
async fn message_send_cannot_satisfy_auth_with_message_content() {
    let e = engine();
    let task_id = seed_task(&e).await;
    e.transition_task(&scope(), &task_id, TaskState::Working, None)
        .await
        .unwrap();
    e.pause_for_authorization(
        &scope(),
        &task_id,
        acteon_core::TaskAuthorizationRequirement {
            verifier_id: "test-verifier".into(),
            verifier_revision: 1,
            authorization_request_id: "request-1".into(),
            recipient: acteon_core::PrincipalIdentity::new(
                "test-agent",
                acteon_core::PrincipalKind::Agent,
            )
            .unwrap(),
            credential_authority: "test-authority".into(),
            audience: "test-audience".into(),
            required_scopes: vec!["read".into()],
        },
        None,
        None,
    )
    .await
    .unwrap();
    let mut response = user_message("bearer secret");
    response.task_id = Some(task_id.clone());
    let error = method_message_send(&e, &scope(), MessageSendParams { message: response })
        .await
        .unwrap_err();
    assert_eq!(error.code, INVALID_PARAMS);
    assert!(error.message.contains("trusted authorization flow"));
    assert_eq!(
        e.get_task(&scope(), &task_id)
            .await
            .unwrap()
            .unwrap()
            .status
            .state,
        TaskState::AuthRequired
    );
}

#[tokio::test]
async fn message_send_rejects_empty_parts() {
    let e = engine();
    let mut msg = user_message("x");
    msg.parts.clear();
    let err = method_message_send(&e, &scope(), MessageSendParams { message: msg })
        .await
        .unwrap_err();
    assert_eq!(err.code, INVALID_PARAMS);
}

#[tokio::test]
async fn tasks_get_returns_task_and_trims_history() {
    let e = engine();
    let task = method_message_send(
        &e,
        &scope(),
        MessageSendParams {
            message: user_message("one"),
        },
    )
    .await
    .unwrap();
    let mut second = user_message("two");
    second.task_id = Some(task.id.clone());
    method_message_send(&e, &scope(), MessageSendParams { message: second })
        .await
        .unwrap();

    let full = method_tasks_get(
        &e,
        &scope(),
        TaskQueryParams {
            id: task.id.clone(),
            history_length: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(full.history.len(), 2);

    let trimmed = method_tasks_get(
        &e,
        &scope(),
        TaskQueryParams {
            id: task.id.clone(),
            history_length: Some(1),
        },
    )
    .await
    .unwrap();
    assert_eq!(trimmed.history.len(), 1);
    assert_eq!(trimmed.history[0].parts[0].text.as_deref(), Some("two"));
}

#[tokio::test]
async fn tasks_get_missing_is_task_not_found() {
    let e = engine();
    let err = method_tasks_get(
        &e,
        &scope(),
        TaskQueryParams {
            id: "ghost".into(),
            history_length: None,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, TASK_NOT_FOUND);
    assert_eq!(err.http_status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn tasks_cancel_cancels_a_live_task() {
    let e = engine();
    let id = seed_task(&e).await;
    let canceled = method_tasks_cancel(None, &e, &scope(), TaskIdParams { id: id.clone() })
        .await
        .unwrap();
    assert_eq!(canceled.status.state, TaskState::Canceled);
}

#[tokio::test]
async fn tasks_cancel_on_terminal_is_not_cancelable() {
    let e = engine();
    let id = seed_task(&e).await;
    method_tasks_cancel(None, &e, &scope(), TaskIdParams { id: id.clone() })
        .await
        .unwrap();
    let err = method_tasks_cancel(None, &e, &scope(), TaskIdParams { id: id.clone() })
        .await
        .unwrap_err();
    assert_eq!(err.code, TASK_NOT_CANCELABLE);
    assert_eq!(err.http_status(), StatusCode::CONFLICT);
}

#[test]
fn version_negotiation() {
    let mut h = HeaderMap::new();
    assert!(negotiate_version(&h).is_ok()); // absent — accepted
    h.insert(A2A_VERSION_HEADER, A2A_PROTOCOL_VERSION.parse().unwrap());
    assert!(negotiate_version(&h).is_ok()); // matching — accepted
    h.insert(A2A_VERSION_HEADER, "0.1".parse().unwrap());
    let err = negotiate_version(&h).unwrap_err();
    assert_eq!(err.code, VERSION_NOT_SUPPORTED);
    assert_eq!(err.http_status(), StatusCode::BAD_REQUEST);
}

#[test]
fn engine_error_maps_to_a2a_error() {
    let nf: A2aError = TaskEngineError::NotFound("t1".into()).into();
    assert_eq!(nf.code, TASK_NOT_FOUND);

    let cas: A2aError = TaskEngineError::CasExhausted("t1".into()).into();
    assert_eq!(cas.code, INTERNAL_ERROR);

    // A serde failure must not leak its detail to the caller
    // (CWE-209) — the message is opaque.
    let serde_err = serde_json::from_str::<i32>("not-a-number").unwrap_err();
    let masked: A2aError = TaskEngineError::Serde(serde_err).into();
    assert_eq!(masked.code, INTERNAL_ERROR);
    assert_eq!(masked.message, "internal error");
}

#[tokio::test]
async fn rpc_notification_gets_no_response() {
    let e = engine();
    let id = seed_task(&e).await;
    // A request object with no `id` member is a notification.
    let payload = json!({
        "jsonrpc": "2.0",
        "method": "tasks/get",
        "params": { "id": id },
    });
    let reply = handle_rpc_payload(None, &e, &scope(), payload).await;
    assert!(matches!(reply, RpcReply::Empty));
}

#[tokio::test]
async fn rpc_request_with_null_id_still_answered() {
    let e = engine();
    let id = seed_task(&e).await;
    // A present `"id": null` is a request, not a notification.
    let payload = json!({
        "jsonrpc": "2.0",
        "method": "tasks/get",
        "params": { "id": id },
        "id": null,
    });
    match handle_rpc_payload(None, &e, &scope(), payload).await {
        RpcReply::Single(resp) => {
            assert_eq!(resp.id, Value::Null);
            assert!(resp.result.is_some());
        }
        other => panic!("expected a single response, got {other:?}"),
    }
}

#[tokio::test]
async fn rpc_batch_mixes_requests_and_notifications() {
    let e = engine();
    let id = seed_task(&e).await;
    let payload = json!([
        { "jsonrpc": "2.0", "method": "tasks/get", "params": {"id": id}, "id": 1 },
        // notification — no `id`, processed but not answered
        { "jsonrpc": "2.0", "method": "tasks/get", "params": {"id": id} },
        { "jsonrpc": "2.0", "method": "tasks/get", "params": {"id": id}, "id": 2 },
    ]);
    match handle_rpc_payload(None, &e, &scope(), payload).await {
        RpcReply::Batch(resps) => {
            // Two id-bearing requests answered; the notification omitted.
            assert_eq!(resps.len(), 2);
            assert_eq!(resps[0].id, json!(1));
            assert_eq!(resps[1].id, json!(2));
        }
        other => panic!("expected a batch, got {other:?}"),
    }
}

#[tokio::test]
async fn rpc_batch_of_only_notifications_is_empty() {
    let e = engine();
    let id = seed_task(&e).await;
    let payload = json!([
        { "jsonrpc": "2.0", "method": "tasks/get", "params": {"id": id} },
        { "jsonrpc": "2.0", "method": "tasks/get", "params": {"id": id} },
    ]);
    assert!(matches!(
        handle_rpc_payload(None, &e, &scope(), payload).await,
        RpcReply::Empty
    ));
}

#[tokio::test]
async fn rpc_empty_batch_is_invalid_request() {
    let e = engine();
    match handle_rpc_payload(None, &e, &scope(), json!([])).await {
        RpcReply::Single(resp) => {
            assert_eq!(resp.error.unwrap().code, INVALID_REQUEST);
        }
        other => panic!("expected a single error, got {other:?}"),
    }
}

#[tokio::test]
async fn rpc_unknown_method_is_method_not_found() {
    let e = engine();
    let payload = json!({
        "jsonrpc": "2.0",
        "method": "tasks/teleport",
        "params": {},
        "id": 9,
    });
    match handle_rpc_payload(None, &e, &scope(), payload).await {
        RpcReply::Single(resp) => {
            assert_eq!(resp.error.unwrap().code, METHOD_NOT_FOUND);
        }
        other => panic!("expected a single error, got {other:?}"),
    }
}

#[tokio::test]
async fn v1_unsupported_streaming_has_typed_error_details() {
    let e = engine();
    let payload = json!({
        "jsonrpc": "2.0",
        "method": "SubscribeToTask",
        "params": {"id": "task-1"},
        "id": 10,
    });
    let RpcReply::Single(response) = handle_rpc_payload(None, &e, &scope(), payload).await else {
        panic!("expected a single response");
    };
    let error = response.error.unwrap();
    assert_eq!(error.code, UNSUPPORTED_OPERATION);
    assert_eq!(error.data.unwrap()[0]["reason"], "UNSUPPORTED_OPERATION");
}

#[tokio::test]
async fn rpc_extended_card_without_app_state_is_internal_error() {
    // The method needs an `AppState` for the discovery store. With
    // `state = None` the dispatcher must surface an honest
    // InternalError, not a fabricated empty card.
    let e = engine();
    let payload = json!({
        "jsonrpc": "2.0",
        "method": "agent/getAuthenticatedExtendedCard",
        "id": 1,
    });
    match handle_rpc_payload(None, &e, &scope(), payload).await {
        RpcReply::Single(resp) => {
            let err = resp.error.expect("error envelope");
            assert_eq!(err.code, INTERNAL_ERROR);
            // The message must NOT echo serde details or stack
            // info — see [`engine_error_maps_to_a2a_error`].
            assert!(
                !err.message.contains("AppState"),
                "error message should not leak internal type names: {}",
                err.message
            );
        }
        other => panic!("expected a single error, got {other:?}"),
    }
}

#[tokio::test]
async fn rpc_push_config_methods_without_app_state_are_internal_error() {
    // Each of the four push-config methods needs the `AppState`'s
    // state store. With `state = None` the dispatcher must surface
    // `InternalError` — never a silent no-op.
    let e = engine();
    for (method, params) in &[
        (
            "tasks/pushNotificationConfig/set",
            json!({"taskId": "t1", "pushNotificationConfig": {"url": "https://x"}}),
        ),
        (
            "tasks/pushNotificationConfig/get",
            json!({"taskId": "t1", "pushNotificationConfigId": "c1"}),
        ),
        ("tasks/pushNotificationConfig/list", json!({"taskId": "t1"})),
        (
            "tasks/pushNotificationConfig/delete",
            json!({"taskId": "t1", "pushNotificationConfigId": "c1"}),
        ),
        (
            "CreateTaskPushNotificationConfig",
            json!({"taskId": "t1", "url": "https://example.com/push"}),
        ),
        (
            "GetTaskPushNotificationConfig",
            json!({"taskId": "t1", "id": "c1"}),
        ),
        ("ListTaskPushNotificationConfigs", json!({"taskId": "t1"})),
        (
            "DeleteTaskPushNotificationConfig",
            json!({"taskId": "t1", "id": "c1"}),
        ),
    ] {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
            "id": 1,
        });
        let RpcReply::Single(resp) = handle_rpc_payload(None, &e, &scope(), payload).await else {
            panic!("expected a single response for {method}");
        };
        let err = resp.error.unwrap_or_else(|| {
            panic!("{method}: expected an error envelope, got a success");
        });
        assert_eq!(
            err.code, INTERNAL_ERROR,
            "{method}: expected INTERNAL_ERROR for no-AppState path"
        );
    }
}

#[test]
fn v1_push_config_projection_is_schema_closed() {
    let mut config = acteon_core::TaskPushNotificationConfig::new(
        "config-1",
        "task-1",
        "agents",
        "demo",
        "https://example.com/push",
    );
    config.token = Some("push-token".into());
    config.authentication = Some(acteon_core::PushAuthentication {
        schemes: vec!["Bearer".into()],
        credentials: Some("push-secret".into()),
        credentials_ref: None,
    });
    let value = project_v1_push_config(&config).unwrap();
    assert_eq!(value["id"], "config-1");
    assert_eq!(value["taskId"], "task-1");
    assert_eq!(value["authentication"]["scheme"], "Bearer");
    for private in ["namespace", "tenant", "createdAt", "updatedAt"] {
        assert!(
            value.get(private).is_none(),
            "leaked private field {private}"
        );
    }

    let inline = v1_inline_push_input(
        &json!({
            "configuration": {
                "taskPushNotificationConfig": {
                    "id": "inline-1",
                    "url": "https://example.com/inline",
                    "authentication": {"scheme": "Bearer"}
                }
            }
        }),
        &scope(),
    )
    .unwrap()
    .unwrap();
    assert_eq!(inline.id.as_deref(), Some("inline-1"));
    assert_eq!(
        inline.authentication.unwrap().schemes,
        vec!["Bearer".to_string()]
    );

    let blocked = crate::api::a2a_push::SetPushConfigInput {
        id: None,
        url: "http://127.0.0.1/push".into(),
        token: None,
        token_ref: None,
        authentication: None,
    };
    assert_eq!(
        validate_inline_push_before_task(&scope(), &blocked)
            .unwrap_err()
            .code,
        INVALID_PARAMS
    );

    let error = v1_inline_push_input(
        &json!({
            "configuration": {
                "taskPushNotificationConfig": {
                    "taskId": "caller-bound-task",
                    "url": "https://example.com/inline"
                }
            }
        }),
        &scope(),
    )
    .unwrap_err();
    assert_eq!(error.code, INVALID_PARAMS);
}

#[tokio::test]
async fn rpc_push_config_set_invalid_params_is_invalid_params() {
    // The DTO requires `taskId` + `pushNotificationConfig`. A
    // payload missing `taskId` is caught at serde_from_value time
    // before the dispatcher reaches the state-store path, so the
    // error reports INVALID_PARAMS regardless of state availability.
    let e = engine();
    let payload = json!({
        "jsonrpc": "2.0",
        "method": "tasks/pushNotificationConfig/set",
        "params": {"pushNotificationConfig": {"url": "https://x"}},
        "id": 1,
    });
    let RpcReply::Single(resp) = handle_rpc_payload(None, &e, &scope(), payload).await else {
        panic!("expected a single response");
    };
    assert_eq!(resp.error.unwrap().code, INVALID_PARAMS);
}

#[tokio::test]
async fn rpc_bad_jsonrpc_version_is_invalid_request() {
    let e = engine();
    let payload = json!({ "jsonrpc": "1.0", "method": "tasks/get", "id": 1 });
    match handle_rpc_payload(None, &e, &scope(), payload).await {
        RpcReply::Single(resp) => {
            assert_eq!(resp.error.unwrap().code, INVALID_REQUEST);
        }
        other => panic!("expected a single error, got {other:?}"),
    }
}

// -----------------------------------------------------------------
// Codec fuzzing (Phase 5)
//
// Property tests guaranteeing the JSON-RPC + REST codec layers
// never panic on malformed input — generated `serde_json::Value`
// trees, raw arbitrary strings, and arbitrary param-struct
// payloads. "No panic" is the whole contract: a malformed A2A
// request must always degrade into a structured error, never
// crash the worker thread.
// -----------------------------------------------------------------
mod fuzz {
    use super::*;
    use proptest::prelude::*;

    /// Recursive arbitrary `serde_json::Value`. Leaf values
    /// deliberately include JSON-RPC-meaningful strings (method
    /// names, envelope keys) so a fraction of the generated trees
    /// look like real envelopes and exercise the *dispatch* path
    /// rather than only the `InvalidRequest` reject.
    fn arb_json() -> impl Strategy<Value = serde_json::Value> {
        let leaf = prop_oneof![
            Just(serde_json::Value::Null),
            any::<bool>().prop_map(serde_json::Value::Bool),
            any::<i64>().prop_map(|n| serde_json::json!(n)),
            // f64 must stay finite — NaN / ±Inf aren't valid JSON
            // and `serde_json::json!` would refuse to build them.
            any::<f64>()
                .prop_filter("finite", |f| f.is_finite())
                .prop_map(|f| serde_json::json!(f)),
            // `\PC` = any non-control char; arbitrary free strings.
            "\\PC*".prop_map(serde_json::Value::String),
            // Biased toward strings that mean something to the
            // codec so the dispatcher's real branches get hit.
            prop::sample::select(vec![
                "2.0",
                "1.0",
                "jsonrpc",
                "method",
                "params",
                "id",
                "message/send",
                "tasks/get",
                "tasks/cancel",
                "tasks/pushNotificationConfig/set",
                "tasks/pushNotificationConfig/list",
                "agent/getAuthenticatedExtendedCard",
                "message",
                "messageId",
                "taskId",
                "role",
                "user",
                "pushNotificationConfig",
            ])
            .prop_map(|s| serde_json::Value::String(s.to_string())),
        ];
        // Depth 4, up to 48 total nodes, up to 6 children each —
        // deep enough to exercise nested params, bounded enough
        // that 256 cases stay fast.
        leaf.prop_recursive(4, 48, 6, |inner| {
            prop_oneof![
                prop::collection::vec(inner.clone(), 0..6).prop_map(serde_json::Value::Array),
                prop::collection::vec(("\\PC*", inner), 0..6)
                    .prop_map(|kvs| { serde_json::Value::Object(kvs.into_iter().collect()) }),
            ]
        })
    }

    /// proptest bodies are synchronous; the codec is async. A
    /// fresh current-thread runtime per case keeps the cases
    /// fully isolated and costs sub-millisecond to build.
    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("build current-thread runtime")
            .block_on(fut)
    }

    proptest! {
        /// The JSON-RPC codec must never panic on an arbitrary
        /// parsed `Value`. Every input — object, array (batch),
        /// scalar, deeply nested — must map to an `RpcReply`.
        #[test]
        fn handle_rpc_payload_never_panics(v in arb_json()) {
            block_on(async {
                let e = engine();
                // state = None: the AppState-backed methods take
                // their honest-error branch; message/send,
                // tasks/get, tasks/cancel run against the empty
                // engine. Either way the call must return.
                let _reply = handle_rpc_payload(None, &e, &scope(), v).await;
            });
        }

        /// The raw-string entry path the HTTP handler uses:
        /// arbitrary bytes → `serde_json::from_str` → dispatch.
        /// Covers the `PARSE_ERROR` branch and whatever input
        /// happens to parse into a `Value`.
        #[test]
        fn raw_string_parse_then_dispatch_never_panics(s in "\\PC*") {
            block_on(async {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&s) {
                    let e = engine();
                    let _ = handle_rpc_payload(None, &e, &scope(), v).await;
                }
            });
        }

        /// Every JSON-RPC / REST param struct's `Deserialize`
        /// must be total — an arbitrary `Value` yields `Ok` or
        /// `Err`, never a panic. A panic here would be reachable
        /// straight from an unauthenticated request body.
        #[test]
        fn param_struct_deserialization_never_panics(v in arb_json()) {
            let _ = serde_json::from_value::<MessageSendParams>(v.clone());
            let _ = serde_json::from_value::<TaskQueryParams>(v.clone());
            let _ = serde_json::from_value::<TaskIdParams>(v.clone());
            let _ = serde_json::from_value::<PushConfigSetParams>(v.clone());
            let _ = serde_json::from_value::<PushConfigIdParams>(v.clone());
            let _ = serde_json::from_value::<PushConfigListParams>(v);
        }

        /// A non-array, non-object `Value` is structurally
        /// incapable of being a valid JSON-RPC request, so the
        /// codec must answer with exactly one `Single` error —
        /// never a `Batch`, never `Empty`. Pins the "scalars are
        /// Invalid Request" contract under fuzzing.
        #[test]
        fn scalar_payloads_yield_a_single_error(
            v in prop_oneof![
                Just(serde_json::Value::Null),
                any::<bool>().prop_map(serde_json::Value::Bool),
                any::<i64>().prop_map(|n| serde_json::json!(n)),
                "\\PC*".prop_map(serde_json::Value::String),
            ]
        ) {
            block_on(async {
                let e = engine();
                let reply = handle_rpc_payload(None, &e, &scope(), v).await;
                prop_assert!(
                    matches!(reply, RpcReply::Single(_)),
                    "a scalar payload must yield a single error reply, got {reply:?}",
                );
                Ok(())
            })?;
        }
    }
}

// ---- operator-lifecycle gate ----------------------------------------

#[test]
fn write_methods_are_gated_reads_are_not() {
    assert!(is_write_method("message/send"));
    assert!(is_write_method("tasks/cancel"));
    assert!(is_write_method("SendMessage"));
    assert!(is_write_method("SendStreamingMessage"));
    assert!(is_write_method("CancelTask"));
    assert!(is_write_method("CreateTaskPushNotificationConfig"));
    assert!(is_write_method("DeleteTaskPushNotificationConfig"));
    assert!(!is_write_method("tasks/get"));
    assert!(!is_write_method("GetTask"));
    assert!(!is_write_method("agent/getAuthenticatedExtendedCard"));
    assert!(!is_write_method("unknown"));
}

#[test]
fn inline_push_configuration_requires_management() {
    assert!(!payload_requires_management(&json!({
        "method": "SendMessage",
        "params": {
            "message": {"messageId": "m1", "role": "ROLE_USER", "parts": [{"text": "x"}]},
            "configuration": {"returnImmediately": true}
        }
    })));
    assert!(payload_requires_management(&json!({
        "method": "SendMessage",
        "params": {
            "message": {"messageId": "m1", "role": "ROLE_USER", "parts": [{"text": "x"}]},
            "configuration": {
                "taskPushNotificationConfig": {"url": "https://example.com/push"}
            }
        }
    })));
    assert!(!payload_requires_management(&json!({
        "method": "SendStreamingMessage",
        "params": {
            "message": {"messageId": "m2", "role": "ROLE_USER", "parts": [{"text": "x"}]}
        }
    })));
    assert!(payload_requires_management(&json!({
        "method": "SendStreamingMessage",
        "params": {
            "message": {"messageId": "m2", "role": "ROLE_USER", "parts": [{"text": "x"}]},
            "configuration": {
                "taskPushNotificationConfig": {"url": "https://example.com/push"}
            }
        }
    })));
    assert!(!payload_requires_management(
        &json!({"method": "SubscribeToTask"})
    ));
    assert!(payload_requires_management(&json!({
        "method": "CreateTaskPushNotificationConfig",
        "params": {"taskId": "t1", "url": "https://example.com/push"}
    })));
    for method in [
        "GetTaskPushNotificationConfig",
        "ListTaskPushNotificationConfigs",
        "DeleteTaskPushNotificationConfig",
        "tasks/pushNotificationConfig/get",
        "tasks/pushNotificationConfig/list",
    ] {
        assert!(payload_requires_management(&json!({"method": method})));
    }
}

#[test]
fn payload_write_detection_single_and_batch() {
    // Single read → no gate.
    assert!(!payload_has_write_method(
        &json!({"jsonrpc":"2.0","method":"tasks/get","params":{"id":"t"},"id":1})
    ));
    // Single write → gate.
    assert!(payload_has_write_method(
        &json!({"jsonrpc":"2.0","method":"message/send","params":{},"id":1})
    ));
    // Batch of only reads → no gate.
    assert!(!payload_has_write_method(&json!([
        {"jsonrpc":"2.0","method":"tasks/get","params":{"id":"a"},"id":1},
        {"jsonrpc":"2.0","method":"tasks/get","params":{"id":"b"},"id":2},
    ])));
    // Batch containing one write → gate (the whole request is gated).
    assert!(payload_has_write_method(&json!([
        {"jsonrpc":"2.0","method":"tasks/get","params":{"id":"a"},"id":1},
        {"jsonrpc":"2.0","method":"tasks/cancel","params":{"id":"b"},"id":2},
    ])));
    // Non-object scalar → no method, no gate.
    assert!(!payload_has_write_method(&json!("nope")));
}

#[test]
fn active_agent_is_routable() {
    let agent = Agent::new("planner-1", "agents", "demo");
    assert!(agent_routability_rejection(&agent, "agents", "demo", "planner-1").is_none());
}

#[test]
fn banned_agent_is_rejected_with_reason_but_not_operator() {
    use acteon_core::AgentAdminState;
    let mut agent = Agent::new("planner-1", "agents", "demo");
    agent.apply_admin_state(
        AgentAdminState::Banned,
        Some("exfiltration".into()),
        Some("op@acme.io".into()),
        None,
    );
    let (status, body) = agent_routability_rejection(&agent, "agents", "demo", "planner-1")
        .expect("banned agent must be rejected");
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.error.contains("banned"), "{}", body.error);
    assert!(body.error.contains("exfiltration"), "{}", body.error);
    assert!(
        body.error.contains("agents/demo/planner-1"),
        "{}",
        body.error
    );
    // The operator's identity is never leaked in the 403.
    assert!(!body.error.contains("op@acme.io"), "{}", body.error);
}

#[test]
fn suspended_agent_is_rejected_but_expired_suspension_is_routable() {
    use acteon_core::AgentAdminState;
    use chrono::{Duration, Utc};

    let mut suspended = Agent::new("planner-1", "agents", "demo");
    suspended.apply_admin_state(AgentAdminState::Suspended, None, None, None);
    assert!(
        agent_routability_rejection(&suspended, "agents", "demo", "planner-1").is_some(),
        "an active suspension must reject",
    );

    // A suspension whose expiry is in the past reads as Active.
    let mut expired = Agent::new("planner-1", "agents", "demo");
    expired.apply_admin_state(
        AgentAdminState::Suspended,
        None,
        None,
        Some(Utc::now() - Duration::hours(1)),
    );
    assert!(
        agent_routability_rejection(&expired, "agents", "demo", "planner-1").is_none(),
        "an expired suspension must be routable",
    );
}
