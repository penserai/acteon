use super::*;

#[tokio::test]
async fn hosted_authorization_uses_recipient_to_open_and_original_requester_to_resolve() {
    let (webhook_url, provider_calls, entered, release, webhook_task) = pausing_webhook().await;
    let (verifier_url, verifier_calls, verifier_task) = authorization_verifier().await;
    let mut server = Server::configured_authorization(&webhook_url, &verifier_url, true);
    let client = reqwest::Client::new();
    server.ready(&client).await;
    let (task, source) = send_task(&server, &client, "authorization-job").await;
    tokio::time::timeout(Duration::from_secs(10), entered.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    let task_id = task["id"].as_str().unwrap();
    let base = server.task_url(task_id);
    let wrong_recipient = client
        .post(format!("{base}/authorization:request"))
        .bearer_auth("alice-secret")
        .header("a2a-version", "1.0")
        .json(&http_input(
            &json!({"authorizationRequestId":"opaque-flow-42"}),
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_recipient.status(), 404);
    let opened = client
        .post(format!("{base}/authorization:request"))
        .bearer_auth("notifier-secret")
        .header("a2a-version", "1.0")
        .json(&http_input(
            &json!({"authorizationRequestId":"opaque-flow-42"}),
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(opened.status(), 200, "{}", opened.text().await.unwrap());
    let opened: Value = opened.json().await.unwrap();
    assert_eq!(opened["status"]["state"], "auth_required");
    let challenge = opened["pendingApprovalId"].as_str().unwrap();
    let wrong_requester = client
        .post(format!("{base}/authorization:resolve"))
        .bearer_auth("notifier-secret")
        .header("a2a-version", "1.0")
        .header("x-acteon-agent-source-context", &source)
        .json(&http_input(&json!({"challengeId":challenge})))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_requester.status(), 404);
    assert_eq!(verifier_calls.load(Ordering::SeqCst), 0);
    let resolved = client
        .post(format!("{base}/authorization:resolve"))
        .bearer_auth("alice-secret")
        .header("a2a-version", "1.0")
        .header("x-acteon-agent-source-context", source)
        .json(&http_input(&json!({"challengeId":challenge})))
        .send()
        .await
        .unwrap();
    let resolved_status = resolved.status();
    let resolved_body = resolved.text().await.unwrap();
    assert_eq!(
        resolved_status,
        200,
        "{resolved_body}; verifier calls={}; log={}",
        verifier_calls.load(Ordering::SeqCst),
        fs::read_to_string(server.directory.join("server.log")).unwrap_or_default()
    );
    let resolved: Value = serde_json::from_str(&resolved_body).unwrap();
    assert_eq!(resolved["status"]["state"], "working");
    assert_eq!(verifier_calls.load(Ordering::SeqCst), 1);
    release.add_permits(1);
    let completed = await_completed(&server, &client, task_id).await;
    assert_eq!(completed["status"]["state"], "completed");
    assert_eq!(provider_calls.load(Ordering::SeqCst), 1);
    webhook_task.abort();
    verifier_task.abort();
}

#[tokio::test]
async fn missing_wrong_or_unqualified_recipient_prevents_listener_startup() {
    let (url, calls, webhook_task) = webhook().await;
    for (secret, grant) in [
        (None, "incident"),
        (Some("alice-secret"), "incident"),
        (Some("notifier-secret"), "unrelated"),
    ] {
        let mut server = Server::start(&url, secret, grant);
        server.rejected_startup().await;
        assert!(
            server
                .log()
                .contains("agent service state or runtime unavailable"),
            "{}",
            server.log()
        );
        assert!(!server.log().contains("alice-secret"));
        assert!(!server.log().contains("notifier-secret"));
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    webhook_task.abort();
}

#[tokio::test]
async fn peer_submission_action_suffixes_reach_the_governed_handlers() {
    let (url, calls, webhook_task) = webhook().await;
    let mut server = Server::start(&url, Some("notifier-secret"), "incident");
    let client = reqwest::Client::new();
    server.ready(&client).await;
    let task = "11111111-1111-4111-8111-111111111111";
    let submission = "22222222-2222-4222-8222-222222222222";
    let base = format!(
        "{}/a2a/agents/notifier/v1/tasks/{task}/peers/notifier/notify/submissions/{submission}",
        server.url
    );

    for action in ["refresh", "cancel"] {
        let response = client
            .post(format!("{base}:{action}"))
            .bearer_auth("alice-secret")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 404);
        assert_eq!(
            response.json::<Value>().await.unwrap(),
            json!({"error":"agent_peer_source_unavailable"})
        );
    }
    let response = client
        .post(format!("{base}:unknown"))
        .bearer_auth("alice-secret")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 400);
    assert_eq!(
        response.json::<Value>().await.unwrap(),
        json!({"error":"invalid_agent_peer_request"})
    );
    let response = client
        .post(format!("{base}:unknown"))
        .bearer_auth("observer-secret")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
    assert_eq!(
        response.json::<Value>().await.unwrap(),
        json!({"error":"agent_peer_authority_required"})
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    webhook_task.abort();
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // One admitted task and its complete refusal/replay contract.
async fn authenticated_individual_service_accepts_and_replays_without_effect_start() {
    let (url, calls, webhook_task) = webhook().await;
    let mut server = Server::start(&url, Some("notifier-secret"), "incident");
    let client = reqwest::Client::new();
    server.ready(&client).await;
    let request = message("same-message");
    let send = || {
        client
            .post(server.endpoint())
            .bearer_auth("alice-secret")
            .json(&http_input(&request))
    };
    let response = send().send().await.unwrap();
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
    let accepted: Value = response.json().await.unwrap();
    assert_eq!(accepted["status"]["state"], "submitted");
    let response = send().send().await.unwrap();
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
    let replayed: Value = response.json().await.unwrap();
    assert_eq!(accepted["id"], replayed["id"]);
    let response = client
        .post(server.endpoint())
        .bearer_auth("notifier-secret")
        .json(&http_input(&request))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
    let response = client
        .post(server.endpoint())
        .json(&http_input(&request))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 401);
    let response = client
        .post(format!("{}/v1/dispatch", server.url))
        .bearer_auth("alice-secret")
        .header(
            "x-acteon-execution-permits",
            r#"[{"id":"worker-provider","accepted_revision":1}]"#,
        )
        .json(&http_input(&acteon_core::Action::new(
            "prod",
            "acme",
            "incident",
            "execute",
            json!({}),
        )))
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        403,
        "service authority cannot borrow recipient provider authority: {}",
        response.text().await.unwrap()
    );
    let mut changed = request.clone();
    changed["message"]["parts"][0]["text"] = json!("A different operation");
    let response = client
        .post(server.endpoint())
        .bearer_auth("alice-secret")
        .json(&http_input(&changed))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 409);
    let response = send().header("a2a-version", "999").send().await.unwrap();
    assert_eq!(response.status(), 400);
    let task_id = accepted["id"].as_str().unwrap();
    let legacy = format!("{}/a2a/v1/tasks/{task_id}", server.url);
    for response in [
        client
            .get(&legacy)
            .bearer_auth("observer-secret")
            .send()
            .await
            .unwrap(),
        client
            .post(&legacy)
            .bearer_auth("observer-secret")
            .send()
            .await
            .unwrap(),
        client
            .get(format!("{legacy}/events"))
            .bearer_auth("observer-secret")
            .send()
            .await
            .unwrap(),
        client
            .post(format!("{legacy}/pushNotificationConfigs"))
            .bearer_auth("observer-secret")
            .json(&http_input(
                &json!({"url":"https://callbacks.example/task"}),
            ))
            .send()
            .await
            .unwrap(),
    ] {
        assert_eq!(response.status(), 404, "{}", response.text().await.unwrap());
    }
    let mut continuation = message("legacy-continuation");
    continuation["message"]["taskId"] = json!(task_id);
    let response = client
        .post(format!("{}/a2a/v1/message:send", server.url))
        .bearer_auth("observer-secret")
        .json(&http_input(&continuation))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 404, "{}", response.text().await.unwrap());
    let mut injected = request;
    injected["principal"] = json!({"id":"operator","kind":"human"});
    let response = client
        .post(server.endpoint())
        .bearer_auth("alice-secret")
        .json(&http_input(&injected))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 422);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "acceptance cannot itself start a provider effect"
    );
    webhook_task.abort();
}

#[tokio::test]
async fn official_rpc_enters_the_governed_runtime_and_binds_agent_observation_to_its_receipt() {
    let (url, calls, webhook_task) = webhook().await;
    let mut server = Server::configured(
        &url,
        Some("notifier-secret"),
        "incident",
        true,
        "agent",
        &json!({"backend":"memory"}),
    );
    let client = reqwest::Client::new();
    server.ready(&client).await;
    let request = json!({
        "jsonrpc":"2.0",
        "id":"send-1",
        "method":"SendMessage",
        "params":{
            "message":message("official-governed")["message"],
            "configuration":{"returnImmediately":true}
        }
    });
    let response = client
        .post(server.rpc_endpoint())
        .bearer_auth("alice-secret")
        .header("a2a-version", "1.0")
        .json(&http_input(&request))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
    assert_eq!(response.headers()["a2a-version"], "1.0");
    let source = response.headers()["x-acteon-agent-source-context"]
        .to_str()
        .unwrap()
        .to_owned();
    let accepted: Value = response.json().await.unwrap();
    assert_eq!(accepted["id"], "send-1");
    assert_eq!(
        accepted.pointer("/result/task/status/state"),
        Some(&json!("TASK_STATE_SUBMITTED"))
    );
    assert!(accepted.pointer("/result/task/namespace").is_none());
    let task_id = accepted["result"]["task"]["id"].as_str().unwrap();

    let get = json!({
        "jsonrpc":"2.0",
        "id":"get-without-receipt",
        "method":"GetTask",
        "params":{"id":task_id}
    });
    let response = client
        .post(server.rpc_endpoint())
        .bearer_auth("alice-secret")
        .json(&http_input(&get))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let rejected: Value = response.json().await.unwrap();
    assert_eq!(rejected["error"]["code"], -32001);

    let completed = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let response = client
                .post(server.rpc_endpoint())
                .bearer_auth("alice-secret")
                .header("x-acteon-agent-source-context", &source)
                .json(&http_input(&json!({
                    "jsonrpc":"2.0",
                    "id":"get-1",
                    "method":"GetTask",
                    "params":{"id":task_id}
                })))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 200);
            let body: Value = response.json().await.unwrap();
            if body.pointer("/result/status/state") == Some(&json!("TASK_STATE_COMPLETED")) {
                break body;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(completed["result"]["id"], task_id);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let response = client
        .post(server.rpc_endpoint())
        .bearer_auth("alice-secret")
        .header("x-acteon-agent-source-context", &source)
        .json(&http_input(&json!({
            "jsonrpc":"2.0",
            "id":"cancel-1",
            "method":"CancelTask",
            "params":{"id":task_id}
        })))
        .send()
        .await
        .unwrap();
    let terminal: Value = response.json().await.unwrap();
    assert_eq!(terminal["error"]["code"], -32002);
    assert_eq!(
        terminal["error"]["data"][0]["reason"],
        "TASK_NOT_CANCELABLE"
    );
    webhook_task.abort();
}

#[tokio::test]
async fn official_cancel_task_fences_future_starts_without_inventing_provider_finality() {
    let (url, calls, entered, release, webhook_task) = pausing_webhook().await;
    let mut server = Server::configured(
        &url,
        Some("notifier-secret"),
        "incident",
        true,
        "agent",
        &json!({"backend":"memory"}),
    );
    let client = reqwest::Client::new();
    server.ready(&client).await;
    let response = client
        .post(server.rpc_endpoint())
        .bearer_auth("alice-secret")
        .header("a2a-version", "1.0")
        .json(&http_input(&json!({
            "jsonrpc":"2.0", "id":"send-cancel", "method":"SendMessage",
            "params":{
                "message":message("official-cancel")["message"],
                "configuration":{"returnImmediately":true}
            }
        })))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
    let source = response.headers()["x-acteon-agent-source-context"]
        .to_str()
        .unwrap()
        .to_owned();
    let accepted: Value = response.json().await.unwrap();
    let task_id = accepted["result"]["task"]["id"].as_str().unwrap();
    tokio::time::timeout(Duration::from_secs(10), entered.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();

    let response = client
        .post(server.rpc_endpoint())
        .bearer_auth("alice-secret")
        .header("a2a-version", "1.0")
        .header("x-acteon-agent-source-context", &source)
        .json(&http_input(&json!({
            "jsonrpc":"2.0", "id":"cancel-live", "method":"CancelTask",
            "params":{"id":task_id}
        })))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
    let canceled: Value = response.json().await.unwrap();
    assert_eq!(canceled["result"]["status"]["state"], "TASK_STATE_WORKING");
    assert_eq!(
        canceled["result"]["metadata"]["acteonCancellation"]["state"],
        "requested"
    );
    assert_eq!(
        canceled["result"]["metadata"]["acteonCancellation"]["futureStartsBlocked"],
        true
    );
    assert_eq!(
        canceled["result"]["metadata"]["acteonCancellation"]["providerAbort"]["state"],
        "restricted_only"
    );

    release.add_permits(1);
    let completed = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let response = client
                .post(server.rpc_endpoint())
                .bearer_auth("alice-secret")
                .header("a2a-version", "1.0")
                .header("x-acteon-agent-source-context", &source)
                .json(&http_input(&json!({
                    "jsonrpc":"2.0", "id":"get-cancel", "method":"GetTask",
                    "params":{"id":task_id}
                })))
                .send()
                .await
                .unwrap();
            let body: Value = response.json().await.unwrap();
            if body["result"]["status"]["state"] == "TASK_STATE_COMPLETED" {
                break body;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        completed["result"]["metadata"]["acteonCancellation"]["state"],
        "requested"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    webhook_task.abort();
}

#[tokio::test]
async fn official_cancel_task_confirms_a_fenced_local_non_start_and_replays_it() {
    let (url, calls, webhook_task) = webhook().await;
    let mut server = Server::configured(
        &url,
        Some("notifier-secret"),
        "incident",
        false,
        "agent",
        &json!({"backend":"memory"}),
    );
    let client = reqwest::Client::new();
    server.ready(&client).await;
    let response = client
        .post(server.rpc_endpoint())
        .bearer_auth("alice-secret")
        .header("a2a-version", "1.0")
        .json(&http_input(&json!({
            "jsonrpc":"2.0", "id":"send-before-start", "method":"SendMessage",
            "params":{
                "message":message("cancel-before-start")["message"],
                "configuration":{"returnImmediately":true}
            }
        })))
        .send()
        .await
        .unwrap();
    let source = response.headers()["x-acteon-agent-source-context"]
        .to_str()
        .unwrap()
        .to_owned();
    let accepted: Value = response.json().await.unwrap();
    let task_id = accepted["result"]["task"]["id"].as_str().unwrap();
    for request_id in ["cancel-local", "cancel-local-replay"] {
        let response = client
            .post(server.rpc_endpoint())
            .bearer_auth("alice-secret")
            .header("a2a-version", "1.0")
            .header("x-acteon-agent-source-context", &source)
            .json(&http_input(&json!({
                "jsonrpc":"2.0", "id":request_id, "method":"CancelTask",
                "params":{"id":task_id}
            })))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
        let canceled: Value = response.json().await.unwrap();
        assert_eq!(canceled["result"]["status"]["state"], "TASK_STATE_CANCELED");
        assert_eq!(
            canceled["result"]["metadata"]["acteonCancellation"]["state"],
            "confirmed"
        );
        assert_eq!(
            canceled["result"]["metadata"]["acteonCancellation"]["futureStartsBlocked"],
            true
        );
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    webhook_task.abort();
}
