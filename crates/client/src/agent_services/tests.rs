use super::rpc::*;
use super::*;

#[test]
fn push_config_secret_references_round_trip_without_inline_material() {
    let reference = acteon_core::SecretRef::new("vault", "callbacks/main").with_version("v2");
    let input = AgentServicePushConfigInput {
        id: Some("cfg-1".into()),
        url: "https://callback.example/a2a".into(),
        token: None,
        token_ref: Some(reference.clone()),
        authentication: Some(AgentServicePushAuthentication {
            scheme: "Bearer".into(),
            credentials: None,
            credentials_ref: Some(reference),
        }),
    };
    let wire = serde_json::to_value(input).unwrap();
    assert_eq!(wire["tokenRef"]["version"], "v2");
    assert_eq!(
        wire["authentication"]["credentialsRef"]["key"],
        "callbacks/main"
    );
    assert!(wire.get("token").is_none());
    assert!(wire["authentication"].get("credentials").is_none());
}
use axum::{Json, Router, body::to_bytes, extract::Request, response::IntoResponse, routing::any};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU16, Ordering},
};

type RecordedCalls = Arc<Mutex<Vec<(String, Option<String>)>>>;

struct Fixture {
    client: ActeonClient,
    calls: RecordedCalls,
    status: Arc<AtomicU16>,
    source: Arc<AtomicBool>,
    stop_payload: Arc<Mutex<Option<serde_json::Value>>>,
    server: tokio::task::JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}
impl Fixture {
    #[allow(clippy::too_many_lines)]
    async fn new() -> Self {
        let wire: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../clients/contract-fixtures/agent-services.json"
        ))
        .unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let status = Arc::new(AtomicU16::new(200));
        let source = Arc::new(AtomicBool::new(true));
        let stop_payload = Arc::new(Mutex::new(None));
        let (log, code, header, stopped) = (
            calls.clone(),
            status.clone(),
            source.clone(),
            stop_payload.clone(),
        );
        let app = Router::new().fallback(any(move |request: Request| {
            let (wire, log, code, header, stopped) = (
                wire.clone(),
                log.clone(),
                code.clone(),
                header.clone(),
                stopped.clone(),
            );
            async move {
                assert_eq!(request.headers()["authorization"], "Bearer caller-key");
                if request.uri().path() == "/v1/auth/identity" {
                    return Json(serde_json::json!({"credential_id":"caller-key", "auth_method":"api_key",
                        "role":"operator", "principal":null, "scope":{"namespace":"prod","tenant":"acme"}
                    })).into_response();
                }
                assert_eq!(request.headers()["a2a-version"], "1.0");
                let path = percent_encoding::percent_decode_str(request.uri().path())
                    .decode_utf8()
                    .unwrap()
                    .into_owned();
                let source = request
                    .headers()
                    .get(AGENT_SOURCE_CONTEXT_HEADER)
                    .map(|h| h.to_str().unwrap().to_owned());
                log.lock().unwrap().push((path.clone(), source.clone()));
                let status =
                    axum::http::StatusCode::from_u16(code.load(Ordering::SeqCst)).unwrap();
                if status != axum::http::StatusCode::OK {
                    return (
                        status,
                        [("location", "/redirected")],
                        Json(serde_json::json!({"error":"denied"})),
                    )
                        .into_response();
                }
                let has_execution_context = request
                    .headers()
                    .contains_key(AGENT_EXECUTION_CONTEXT_HEADER);
                let has_execution_permits =
                    request.headers().contains_key(EXECUTION_PERMITS_HEADER);
                let accept = request
                    .headers()
                    .get("accept")
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned);
                let raw = to_bytes(request.into_body(), 2 * 1024 * 1024)
                    .await
                    .unwrap();
                if path == "/a2a/agents/notifier" {
                    let body: serde_json::Value = serde_json::from_slice(&raw).unwrap();
                    let method = body["method"].as_str().unwrap();
                    if method == "ListTasks" {
                        assert_eq!(
                            source.as_deref(),
                            wire["jobs"][0]["source_context"].as_str()
                        );
                        assert_eq!(body["params"]["pageSize"], 1);
                        assert_eq!(body["params"]["status"], "TASK_STATE_SUBMITTED");
                        assert_ne!(accept.as_deref(), Some("text/event-stream"));
                        let mut response = Json(serde_json::json!({
                            "jsonrpc":"2.0", "id":body["id"],
                            "result":{
                                "tasks":[{"id":"job-1","status":{"state":"TASK_STATE_SUBMITTED"}}],
                                "nextPageToken":"next-1","pageSize":1,"totalSize":2
                            }
                        }))
                        .into_response();
                        response
                            .headers_mut()
                            .insert("a2a-version", "1.0".parse().unwrap());
                        return response;
                    }
                    if method == "CancelTask" {
                        assert_eq!(source.as_deref(), wire["jobs"][0]["source_context"].as_str());
                        assert_eq!(body["params"]["id"], "job-1");
                        assert_ne!(accept.as_deref(), Some("text/event-stream"));
                        let mut response = Json(serde_json::json!({
                            "jsonrpc":"2.0", "id":body["id"],
                            "result":{"id":"job-1","status":{"state":"TASK_STATE_CANCELED"},
                                "metadata":{"acteonCancellation":{"state":"confirmed","futureStartsBlocked":true}}}
                        })).into_response();
                        response.headers_mut().insert("a2a-version", "1.0".parse().unwrap());
                        return response;
                    }
                    assert_eq!(accept.as_deref(), Some("text/event-stream"));
                    assert!(matches!(method, "SendStreamingMessage" | "SubscribeToTask"));
                    if method == "SubscribeToTask" {
                        assert_eq!(
                            source.as_deref(),
                            wire["jobs"][0]["source_context"].as_str()
                        );
                        assert_eq!(body["params"]["id"], "job-1");
                    }
                    let data = serde_json::json!({
                        "jsonrpc":"2.0", "id":body["id"],
                        "result":{"task":{"id":"job-1","status":{"state":"TASK_STATE_SUBMITTED"}}}
                    });
                    let mut response = (
                        [("content-type", "text/event-stream"), ("a2a-version", "1.0")],
                        format!(": ping\n\ndata: {data}\n\n"),
                    )
                        .into_response();
                    if method == "SendStreamingMessage" {
                        response.headers_mut().insert(
                            AGENT_SOURCE_CONTEXT_HEADER,
                            wire["jobs"][0]["source_context"]
                                .as_str()
                                .unwrap()
                                .parse()
                                .unwrap(),
                        );
                    }
                    return response;
                }
                if !path.contains("/peers/")
                    && (path.ends_with("/authorization:request")
                        || path.ends_with("/authorization:resolve"))
                {
                    let body: serde_json::Value = serde_json::from_slice(&raw).unwrap();
                    if path.ends_with("/authorization:request") {
                        assert!(source.is_none());
                        assert_eq!(body["authorizationRequestId"], "opaque-flow-42");
                        assert_eq!(body.as_object().unwrap().len(), 1);
                    } else {
                        assert_eq!(body["challengeId"], "challenge-42");
                        assert_eq!(
                            source.as_deref(),
                            wire["jobs"][0]["source_context"].as_str()
                        );
                    }
                    let mut response = Json(wire["jobs"][0]["task"].clone()).into_response();
                    response
                        .headers_mut()
                        .insert("a2a-version", "1.0".parse().unwrap());
                    return response;
                }
                if path.contains("/peers/") {
                    assert!(source.is_none());
                    assert!(!has_execution_context);
                    assert!(!has_execution_permits);
                    if path.ends_with(":refresh") || path.ends_with(":cancel") {
                        assert!(raw.is_empty());
                    } else {
                        let body: serde_json::Value = serde_json::from_slice(&raw).unwrap();
                        assert_eq!(body.as_object().unwrap().len(), 1);
                        if path.ends_with("/authorization:resolve") {
                            assert_eq!(body["challengeId"], "challenge-42");
                        } else {
                            assert!(matches!(
                                body["message"]["messageId"].as_str(),
                                Some("peer-1" | "response-1")
                            ));
                        }
                    }
                    let payload = if path.ends_with(":cancel") {
                        serde_json::json!({
                            "submission_id":"f47ac10b-58cc-5372-a567-0e02b2c3d479",
                            "cancellation_id":"67e55044-10b1-526f-9247-bb680e5fe0c8",
                            "status":{"state":"restricted", "task":wire["jobs"][0]["task"]}
                        })
                    } else if path.contains("/submissions/") && path.ends_with("/message:send")
                    {
                        serde_json::json!({
                            "submission_id":"f47ac10b-58cc-5372-a567-0e02b2c3d479",
                            "continuation_id":"67e55044-10b1-526f-9247-bb680e5fe0c8",
                            "status":{"state":"accepted", "task":wire["jobs"][0]["task"],
                                "progress_cursor":"\"task:2\""}
                        })
                    } else if path.ends_with("/authorization:resolve") {
                        let mut task = wire["jobs"][0]["task"].clone();
                        task["status"]["state"] = serde_json::json!("working");
                        serde_json::json!({
                            "submission_id":"f47ac10b-58cc-5372-a567-0e02b2c3d479",
                            "authorization_id":"67e55044-10b1-526f-9247-bb680e5fe0c8",
                            "status":{"state":"resolved", "task":task,
                                "progress_cursor":"\"task:2\""}
                        })
                    } else {
                        serde_json::json!({
                            "submission_id":"f47ac10b-58cc-5372-a567-0e02b2c3d479",
                            "status":{"state":"accepted", "task":wire["jobs"][0]["task"]}
                        })
                    };
                    let mut response = Json(payload).into_response();
                    response
                        .headers_mut()
                        .insert("a2a-version", "1.0".parse().unwrap());
                    return response;
                }
                let index = if raw.is_empty() {
                    usize::from(path.ends_with("job-2") || path.ends_with("job-2/stop"))
                } else {
                    let body: serde_json::Value = serde_json::from_slice(&raw).unwrap();
                    if !path.contains("/tasks/") {
                        assert!(source.is_none());
                    }
                    usize::from(body["message"]["messageId"] == "m2")
                };
                let job = &wire["jobs"][index];
                if let Some(source) = source {
                    assert_eq!(source, job["source_context"].as_str().unwrap());
                }
                let payload = if path.ends_with("/stop") {
                    assert!(raw.is_empty());
                    stopped
                        .lock()
                        .unwrap()
                        .clone()
                        .unwrap_or_else(|| job["stop_response"].clone())
                } else {
                    job["task"].clone()
                };
                let mut response = Json(payload).into_response();
                response
                    .headers_mut()
                    .insert("a2a-version", "1.0".parse().unwrap());
                if header.load(Ordering::SeqCst) {
                    response.headers_mut().insert(
                        AGENT_SOURCE_CONTEXT_HEADER,
                        job["source_context"].as_str().unwrap().parse().unwrap(),
                    );
                }
                response
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let client = ActeonClient::builder(format!("http://{address}"))
            .api_key("caller-key")
            .build()
            .unwrap();
        Self {
            client,
            calls,
            status,
            source,
            stop_payload,
            server,
        }
    }
}
#[tokio::test]
async fn official_agent_streams_preserve_request_identity_and_source_out_of_band() {
    let fixture = Fixture::new().await;
    let message = TaskMessage::text("m1", acteon_core::TaskRole::User, "one");
    let mut sent = fixture
        .client
        .agent_service_send_streaming_message("notifier", &message)
        .await
        .unwrap();
    assert!(sent.source_context().is_some_and(valid_source));
    assert_eq!(sent.next().await.unwrap().unwrap()["task"]["id"], "job-1");

    let receipt = fixture
        .client
        .agent_service_send_message("notifier", &message)
        .await
        .unwrap();
    let mut subscribed = fixture
        .client
        .agent_service_subscribe_task(&receipt)
        .await
        .unwrap();
    assert!(subscribed.source_context().is_none());
    assert_eq!(
        subscribed.next().await.unwrap().unwrap()["task"]["id"],
        "job-1"
    );
    let canceled = fixture
        .client
        .agent_service_cancel_task(&receipt)
        .await
        .unwrap();
    assert_eq!(canceled["id"], "job-1");
    assert_eq!(
        canceled["metadata"]["acteonCancellation"]["state"],
        "confirmed"
    );
    let page = fixture
        .client
        .agent_service_list_tasks(
            "notifier",
            &AgentServiceListOptions {
                status: Some(TaskState::Submitted),
                page_size: Some(1),
                ..AgentServiceListOptions::default()
            },
            Some(&receipt),
        )
        .await
        .unwrap();
    assert_eq!(page.tasks[0]["id"], "job-1");
    assert_eq!(page.next_page_token, "next-1");
    assert_eq!(page.total_size, 2);
    assert!(
        fixture
            .calls
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .0
            .ends_with("/agents/notifier")
    );
}

#[test]
fn official_agent_stream_frames_require_exact_identity_and_object_results() {
    let request_id = serde_json::json!("stream:m1");
    let result = parse_agent_a2a_result(
        r#"{"jsonrpc":"2.0","id":"stream:m1","result":{"task":{"id":"job-1"}}}"#,
        &request_id,
    )
    .unwrap();
    assert_eq!(result["task"]["id"], "job-1");
    assert!(
        parse_agent_a2a_result(r#"{"jsonrpc":"2.0","id":"other","result":{}}"#, &request_id,)
            .is_err()
    );
    assert!(
        parse_agent_a2a_result(
            r#"{"jsonrpc":"2.0","id":"stream:m1","result":"unsafe"}"#,
            &request_id,
        )
        .is_err()
    );
}

#[test]
fn official_agent_task_pages_reject_private_or_inconsistent_results() {
    let valid = parse_agent_service_task_page(&serde_json::json!({
        "tasks":[{"id":"job-1","status":{"state":"TASK_STATE_WORKING"}}],
        "nextPageToken":"", "pageSize":50, "totalSize":1
    }))
    .unwrap();
    assert_eq!(valid.total_size, 1);
    assert!(
        parse_agent_service_task_page(&serde_json::json!({
            "tasks":[{"id":"job-1","status":{},"namespace":"private"}],
            "nextPageToken":"", "pageSize":50, "totalSize":1
        }))
        .is_err()
    );
    assert!(
        parse_agent_service_task_page(&serde_json::json!({
            "tasks":[{"id":"job-1","status":{}}],
            "nextPageToken":"", "pageSize":1, "totalSize":0
        }))
        .is_err()
    );
}

#[test]
fn official_agent_push_pages_are_schema_and_task_bound() {
    let page = parse_agent_service_push_page(
        &serde_json::json!({
            "configs":[{"id":"cfg-1","taskId":"job-1","url":"https://hooks.example/a2a",
                "authentication":{"scheme":"Bearer","credentials":"secret"}}],
            "nextPageToken":""
        }),
        "job-1",
    )
    .unwrap();
    assert_eq!(page.configs[0].id, "cfg-1");
    let rendered = format!("{:?}", page.configs[0]);
    assert!(!rendered.contains("secret"));
    assert!(rendered.contains("<redacted>"));
    assert!(
        parse_agent_service_push_page(
            &serde_json::json!({
                "configs":[{"id":"cfg-1","taskId":"other","url":"https://hooks.example/a2a"}],
                "nextPageToken":""
            }),
            "job-1",
        )
        .is_err()
    );
    assert!(
        parse_agent_service_push_page(
            &serde_json::json!({"configs":[],"nextPageToken":"","private":true}),
            "job-1",
        )
        .is_err()
    );
}
#[tokio::test]
async fn peer_tool_sends_only_message_and_validates_durable_receipt() {
    let fixture = Fixture::new().await;
    let source = fixture
        .client
        .agent_service_send_message(
            "notifier",
            &TaskMessage::text("m1", acteon_core::TaskRole::User, "one"),
        )
        .await
        .unwrap();
    let receipt = fixture
        .client
        .agent_service_send_peer(
            &source,
            "team/resolver",
            "diagnose",
            &TaskMessage::text("peer-1", acteon_core::TaskRole::User, "inspect"),
        )
        .await
        .unwrap();
    assert_eq!(
        receipt.submission_id,
        "f47ac10b-58cc-5372-a567-0e02b2c3d479"
    );
    assert!(matches!(
        receipt.status,
        AgentPeerSendStatus::Accepted { .. }
    ));
    assert!(
        fixture.calls.lock().unwrap()[1]
            .0
            .ends_with("/tasks/job-1/peers/team/resolver/diagnose/message:send")
    );
    let refreshed = fixture
        .client
        .agent_service_refresh_peer(&source, "team/resolver", "diagnose", &receipt)
        .await
        .unwrap();
    assert_eq!(refreshed.submission_id, receipt.submission_id);
    assert!(fixture.calls.lock().unwrap()[2].0.ends_with(
        "/peers/team/resolver/diagnose/submissions/f47ac10b-58cc-5372-a567-0e02b2c3d479:refresh"
    ));
    let canceled = fixture
        .client
        .agent_service_cancel_peer(&source, "team/resolver", "diagnose", &receipt)
        .await
        .unwrap();
    assert!(matches!(
        canceled.status,
        AgentPeerCancelStatus::Restricted { .. }
    ));
    assert!(fixture.calls.lock().unwrap()[3].0.ends_with(
        "/peers/team/resolver/diagnose/submissions/f47ac10b-58cc-5372-a567-0e02b2c3d479:cancel"
    ));
    let continued = fixture
        .client
        .agent_service_continue_peer(
            &source,
            "team/resolver",
            "diagnose",
            &receipt,
            &TaskMessage::text(
                "response-1",
                acteon_core::TaskRole::User,
                "use policy sev-1",
            ),
        )
        .await
        .unwrap();
    assert!(matches!(
        continued.status,
        AgentPeerContinuationStatus::Accepted { .. }
    ));
    assert!(fixture.calls.lock().unwrap()[4].0.ends_with(
        "/peers/team/resolver/diagnose/submissions/f47ac10b-58cc-5372-a567-0e02b2c3d479/message:send"
    ));
    let authorized = fixture
        .client
        .agent_service_authorize_peer(
            &source,
            "team/resolver",
            "diagnose",
            &receipt,
            "challenge-42",
        )
        .await
        .unwrap();
    assert!(matches!(
        authorized.status,
        AgentPeerAuthorizationStatus::Resolved { .. }
    ));
    assert!(fixture.calls.lock().unwrap()[5].0.ends_with(
        "/peers/team/resolver/diagnose/submissions/f47ac10b-58cc-5372-a567-0e02b2c3d479/authorization:resolve"
    ));
}

#[tokio::test]
async fn task_continuation_retains_source_provenance() {
    let fixture = Fixture::new().await;
    let receipt = fixture
        .client
        .agent_service_send_message(
            "notifier",
            &TaskMessage::text("m1", acteon_core::TaskRole::User, "one"),
        )
        .await
        .unwrap();
    let mut response = TaskMessage::text(
        "response-1",
        acteon_core::TaskRole::User,
        "use policy sev-1",
    );
    response.task_id = Some(receipt.task_id().into());
    response.context_id.clone_from(&receipt.task.context_id);
    response.metadata.insert(
        acteon_core::TASK_CHALLENGE_ID_METADATA_KEY.into(),
        serde_json::json!("challenge-1"),
    );
    let task = fixture
        .client
        .agent_service_continue_task(&receipt, &response)
        .await
        .unwrap();
    assert_eq!(task.id, receipt.task_id());
    let call = fixture.calls.lock().unwrap().last().unwrap().clone();
    assert!(call.0.ends_with("/tasks/job-1/message:send"));
    assert_eq!(call.1.as_deref(), Some(receipt.source_context()));
}

#[tokio::test]
async fn authorization_helpers_send_only_opaque_handles_with_correct_identity() {
    let fixture = Fixture::new().await;
    let receipt = fixture
        .client
        .agent_service_send_message(
            "notifier",
            &TaskMessage::text("m1", acteon_core::TaskRole::User, "one"),
        )
        .await
        .unwrap();
    fixture
        .client
        .agent_service_request_authorization("notifier", receipt.task_id(), "opaque-flow-42")
        .await
        .unwrap();
    fixture
        .client
        .agent_service_resolve_authorization(&receipt, "challenge-42")
        .await
        .unwrap();
    let calls = fixture.calls.lock().unwrap();
    assert!(calls[1].0.ends_with("/tasks/job-1/authorization:request"));
    assert!(calls[1].1.is_none());
    assert!(calls[2].0.ends_with("/tasks/job-1/authorization:resolve"));
    assert_eq!(calls[2].1.as_deref(), Some(receipt.source_context()));
}
#[tokio::test]
async fn original_receipt_identity_survives_task_mutation_and_host_serialization() {
    let fixture = Fixture::new().await;
    let first = TaskMessage::text("m1", acteon_core::TaskRole::User, "one");
    let second = TaskMessage::text("m2", acteon_core::TaskRole::User, "two");
    let (first, second) = tokio::join!(
        fixture
            .client
            .agent_service_send_message("notifier", &first),
        fixture
            .client
            .agent_service_send_message("notifier", &second)
    );
    let mut first = first.unwrap();
    first.task.id = "tampered-model-id".into();
    let restored: AgentServiceReceipt =
        serde_json::from_str(&serde_json::to_string(&first).unwrap()).unwrap();
    let task = fixture
        .client
        .agent_service_get_task(&restored)
        .await
        .unwrap();
    assert_eq!(task.id, "job-1");
    assert_eq!(
        fixture
            .client
            .agent_service_get_task(&second.unwrap())
            .await
            .unwrap()
            .id,
        "job-2"
    );
    assert!(!format!("{restored:?}").contains(restored.source_context()));
    let stopped = fixture
        .client
        .agent_service_stop_task(&restored)
        .await
        .unwrap();
    assert!(stopped.future_starts_blocked);
    assert!(matches!(
        stopped.provider_abort,
        Some(AgentServiceProviderAbort::RestrictedOnly)
    ));
    assert_eq!(stopped.task.id, "job-1");
    assert_eq!(stopped.task.status.state, acteon_core::TaskState::Submitted);
    assert_eq!(fixture.calls.lock().unwrap().len(), 5);
}
#[tokio::test]
async fn governed_parent_context_and_permits_are_request_local() {
    let wire: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../clients/contract-fixtures/agent-services.json"
    ))
    .unwrap();
    let expected = wire.clone();
    let app = Router::new().fallback(any(move |request: Request| {
        let wire = expected.clone();
        async move {
            if request.uri().path() == "/v1/auth/identity" {
                assert!(request.headers().get(AGENT_EXECUTION_CONTEXT_HEADER).is_none());
                assert!(request.headers().get(EXECUTION_PERMITS_HEADER).is_none());
                return Json(serde_json::json!({"credential_id":"caller-key", "auth_method":"api_key",
                    "role":"operator", "principal":null, "scope":{"namespace":"prod","tenant":"acme"}
                })).into_response();
            }
            assert!(request.headers().get(AGENT_SOURCE_CONTEXT_HEADER).is_none());
            assert_eq!(
                request.headers()[AGENT_EXECUTION_CONTEXT_HEADER],
                wire["parent"]["execution_context"].as_str().unwrap()
            );
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(
                    request.headers()[EXECUTION_PERMITS_HEADER]
                        .to_str()
                        .unwrap()
                )
                .unwrap(),
                wire["parent"]["permits"]
            );
            let mut response = Json(wire["jobs"][0]["task"].clone()).into_response();
            response
                .headers_mut()
                .insert("a2a-version", "1.0".parse().unwrap());
            response.headers_mut().insert(
                AGENT_SOURCE_CONTEXT_HEADER,
                wire["jobs"][0]["source_context"]
                    .as_str()
                    .unwrap()
                    .parse()
                    .unwrap(),
            );
            response
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = ActeonClient::builder(format!("http://{address}"))
        .build()
        .unwrap();
    let context: ExecutionContextReference = serde_json::from_slice(
        &URL_SAFE_NO_PAD
            .decode(wire["parent"]["execution_context"].as_str().unwrap())
            .unwrap(),
    )
    .unwrap();
    let permits: Vec<PermitReference> =
        serde_json::from_value(wire["parent"]["permits"].clone()).unwrap();
    client
        .agent_service_send_message_with_parent(
            "notifier",
            &TaskMessage::text("m1", acteon_core::TaskRole::User, "one"),
            AgentServiceParent {
                execution_context: &context,
                permits: &permits,
            },
        )
        .await
        .unwrap();
    server.abort();
}
#[test]
fn provider_abort_status_validation_is_exact() {
    for status in [
        AgentServiceProviderAbort::RestrictedOnly,
        AgentServiceProviderAbort::Uncertain {
            attempt_id: "f47ac10b-58cc-5372-a567-0e02b2c3d479".into(),
        },
        AgentServiceProviderAbort::Reconciled {
            proof_digest: "a".repeat(64),
        },
    ] {
        assert!(status.valid());
    }
    for status in [
        AgentServiceProviderAbort::Uncertain {
            attempt_id: "f47ac10b-58cc-4372-a567-0e02b2c3d479".into(),
        },
        AgentServiceProviderAbort::Reconciled {
            proof_digest: "A".repeat(64),
        },
    ] {
        assert!(!status.valid());
    }
}
#[test]
fn peer_discovery_accepts_only_safe_exact_registry_options() {
    let option: AgentPeerSelectionOption = serde_json::from_value(serde_json::json!({
        "agent_id":"resolver", "skill":"diagnose",
        "description_untrusted":"Investigates incidents", "card_version":"v1",
        "binding_digest":"a".repeat(64), "checked_at_ms":42
    }))
    .unwrap();
    assert!(valid_peer_option(&option, "diagnose"));
    assert!(!valid_peer_option(&option, "remediate"));
    assert!(
        serde_json::to_value(option)
            .unwrap()
            .get("endpoint")
            .is_none()
    );
}
#[tokio::test]
async fn missing_header_errors_and_redirects_never_return_fake_receipts_or_retry() {
    let fixture = Fixture::new().await;
    let message = TaskMessage::text("m1", acteon_core::TaskRole::User, "one");
    fixture.source.store(false, Ordering::SeqCst);
    assert!(matches!(
        fixture
            .client
            .agent_service_send_message("notifier", &message)
            .await,
        Err(Error::Deserialization(_))
    ));
    for status in [403, 404, 409, 429, 503, 307] {
        fixture.status.store(status, Ordering::SeqCst);
        assert!(
            matches!(fixture.client.agent_service_send_message("notifier", &message).await, Err(Error::Http { status: actual, .. }) if actual == status)
        );
    }
    assert_eq!(fixture.calls.lock().unwrap().len(), 7);
}
#[tokio::test]
async fn stop_refuses_false_acknowledgements_foreign_tasks_and_failed_http_without_retry() {
    let f = Fixture::new().await;
    let receipt = f
        .client
        .agent_service_send_message(
            "notifier",
            &TaskMessage::text("m1", acteon_core::TaskRole::User, "one"),
        )
        .await
        .unwrap();
    let wire: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../clients/contract-fixtures/agent-services.json"
    ))
    .unwrap();
    for payload in [
        serde_json::Value::Null,
        serde_json::json!({}),
        serde_json::json!({"task":wire["jobs"][0]["task"],"future_starts_blocked":false}),
        serde_json::json!({"task":wire["jobs"][0]["task"],"future_starts_blocked":"true"}),
        serde_json::json!({"task":wire["jobs"][1]["task"],"future_starts_blocked":true}),
        serde_json::json!({"task":wire["jobs"][0]["task"],"future_starts_blocked":true,"provider_abort":{"state":"reconciled","proof_digest":"not-a-digest"}}),
    ] {
        *f.stop_payload.lock().unwrap() = Some(payload);
        assert!(matches!(
            f.client.agent_service_stop_task(&receipt).await,
            Err(Error::Deserialization(_))
        ));
    }
    for status in [403, 404, 409, 429, 503, 307] {
        f.status.store(status, Ordering::SeqCst);
        assert!(
            matches!(f.client.agent_service_stop_task(&receipt).await, Err(Error::Http {status:actual, ..}) if actual == status)
        );
    }
    assert_eq!(f.calls.lock().unwrap().len(), 13);
}
