use super::*;

#[tokio::test]
async fn official_list_tasks_pages_only_governed_tasks_visible_to_the_current_source() {
    let (url, calls, webhook_task) = webhook().await;
    let mut server = Server::configured(
        &url,
        Some("notifier-secret"),
        "incident",
        false,
        "human",
        &json!({"backend":"memory"}),
    );
    let client = reqwest::Client::new();
    server.ready(&client).await;
    let mut accepted_ids = Vec::new();
    for (rpc_id, message_id) in [("send-list-1", "list-1"), ("send-list-2", "list-2")] {
        let response = client
            .post(server.rpc_endpoint())
            .bearer_auth("alice-secret")
            .header("a2a-version", "1.0")
            .json(&http_input(&json!({
                "jsonrpc":"2.0", "id":rpc_id, "method":"SendMessage",
                "params":{
                    "message":message(message_id)["message"],
                    "configuration":{"returnImmediately":true}
                }
            })))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
        let body: Value = response.json().await.unwrap();
        accepted_ids.push(body["result"]["task"]["id"].as_str().unwrap().to_owned());
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let first: Value = client
        .post(server.rpc_endpoint())
        .bearer_auth("alice-secret")
        .header("a2a-version", "1.0")
        .json(&http_input(&json!({
            "jsonrpc":"2.0", "id":"list-first", "method":"ListTasks",
            "params":{"pageSize":1,"historyLength":0,"includeArtifacts":false}
        })))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(first["result"]["totalSize"], 2);
    assert_eq!(first["result"]["pageSize"], 1);
    assert_eq!(first["result"]["tasks"].as_array().unwrap().len(), 1);
    assert!(first["result"]["tasks"][0].get("history").is_none());
    assert!(first["result"]["tasks"][0].get("artifacts").is_none());
    assert!(
        first["result"]["tasks"][0]
            .pointer("/metadata/acteon_governed_execution")
            .is_none()
    );
    // The second acceptance has the later update time and must sort first.
    assert_eq!(first["result"]["tasks"][0]["id"], accepted_ids[1]);
    let token = first["result"]["nextPageToken"].as_str().unwrap();
    assert!(!token.is_empty());

    let second: Value = client
        .post(server.rpc_endpoint())
        .bearer_auth("alice-secret")
        .header("a2a-version", "1.0")
        .json(&http_input(&json!({
            "jsonrpc":"2.0", "id":"list-second", "method":"ListTasks",
            "params":{
                "pageSize":1,"pageToken":token,"historyLength":0,
                "includeArtifacts":false
            }
        })))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(second["result"]["totalSize"], 2);
    assert_eq!(second["result"]["tasks"][0]["id"], accepted_ids[0]);
    assert_eq!(second["result"]["nextPageToken"], "");

    let mismatched: Value = client
        .post(server.rpc_endpoint())
        .bearer_auth("alice-secret")
        .header("a2a-version", "1.0")
        .json(&http_input(&json!({
            "jsonrpc":"2.0", "id":"list-mismatch", "method":"ListTasks",
            "params":{
                "pageSize":1,"pageToken":token,"historyLength":1,
                "includeArtifacts":false
            }
        })))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(mismatched["error"]["code"], -32602);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    webhook_task.abort();
}

#[tokio::test]
async fn official_governed_push_configs_require_management_and_exact_source_authority() {
    let (url, calls, webhook_task) = webhook().await;
    let mut server = Server::configured(
        &url,
        Some("notifier-secret"),
        "incident",
        false,
        "human",
        &json!({"backend":"memory"}),
    );
    let client = reqwest::Client::new();
    server.ready(&client).await;
    let accepted: Value = client
        .post(server.rpc_endpoint())
        .bearer_auth("alice-manager-secret")
        .header("a2a-version", "1.0")
        .json(&http_input(&json!({
            "jsonrpc":"2.0", "id":"push-task", "method":"SendMessage",
            "params":{"message":message("push-task")["message"],
                "configuration":{"returnImmediately":true}}
        })))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let task_id = accepted["result"]["task"]["id"].as_str().unwrap();
    let create = json!({
        "jsonrpc":"2.0", "id":"push-create", "method":"CreateTaskPushNotificationConfig",
        "params":{"taskId":task_id,"id":"ops-hook","url":"https://hooks.example/a2a",
            "token":"session-token","authentication":{"scheme":"Bearer","credentials":"hook-secret"}}
    });

    let denied = client
        .post(server.rpc_endpoint())
        .bearer_auth("alice-secret")
        .header("a2a-version", "1.0")
        .json(&http_input(&create))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 403);

    let created: Value = client
        .post(server.rpc_endpoint())
        .bearer_auth("alice-manager-secret")
        .header("a2a-version", "1.0")
        .json(&http_input(&create))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(created["result"]["id"], "ops-hook");
    assert_eq!(created["result"]["taskId"], task_id);
    assert_eq!(created["result"]["authentication"]["scheme"], "Bearer");

    let listed: Value = client
        .post(server.rpc_endpoint())
        .bearer_auth("alice-manager-secret")
        .header("a2a-version", "1.0")
        .json(&http_input(&json!({
            "jsonrpc":"2.0", "id":"push-list", "method":"ListTaskPushNotificationConfigs",
            "params":{"taskId":task_id,"pageSize":1}
        })))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed["result"]["configs"].as_array().unwrap().len(), 1);
    assert_eq!(listed["result"]["nextPageToken"], "");

    let deleted: Value = client
        .post(server.rpc_endpoint())
        .bearer_auth("alice-manager-secret")
        .header("a2a-version", "1.0")
        .json(&http_input(&json!({
            "jsonrpc":"2.0", "id":"push-delete", "method":"DeleteTaskPushNotificationConfig",
            "params":{"taskId":task_id,"id":"ops-hook"}
        })))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(deleted["result"], json!({}));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    webhook_task.abort();
}

#[tokio::test]
async fn official_governed_inline_push_is_deterministic_on_exact_send_replay() {
    let (url, calls, webhook_task) = webhook().await;
    let mut server = Server::configured(
        &url,
        Some("notifier-secret"),
        "incident",
        false,
        "human",
        &json!({"backend":"memory"}),
    );
    let client = reqwest::Client::new();
    server.ready(&client).await;
    let send = json!({
        "jsonrpc":"2.0", "id":"inline-send", "method":"SendMessage",
        "params":{"message":message("inline-push")["message"],"configuration":{
            "returnImmediately":true,
            "taskPushNotificationConfig":{"url":"https://hooks.example/inline"}
        }}
    });
    let mut task_id = String::new();
    for _ in 0..2 {
        let response: Value = client
            .post(server.rpc_endpoint())
            .bearer_auth("alice-manager-secret")
            .header("a2a-version", "1.0")
            .json(&http_input(&send))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let observed = response["result"]["task"]["id"].as_str().unwrap();
        if task_id.is_empty() {
            task_id = observed.to_owned();
        } else {
            assert_eq!(observed, task_id);
        }
    }
    let listed: Value = client
        .post(server.rpc_endpoint())
        .bearer_auth("alice-manager-secret")
        .header("a2a-version", "1.0")
        .json(&http_input(&json!({
            "jsonrpc":"2.0", "id":"inline-list", "method":"ListTaskPushNotificationConfigs",
            "params":{"taskId":task_id}
        })))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed["result"]["configs"].as_array().unwrap().len(), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    webhook_task.abort();
}

#[tokio::test]
async fn official_list_tasks_requires_the_exact_job_receipt_for_agent_sources() {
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
            "jsonrpc":"2.0", "id":"send-agent-list", "method":"SendMessage",
            "params":{
                "message":message("agent-list")["message"],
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

    for (source_header, expected_total) in [(None, 0), (Some(source.as_str()), 1)] {
        let mut request = client
            .post(server.rpc_endpoint())
            .bearer_auth("alice-secret")
            .header("a2a-version", "1.0")
            .json(&http_input(&json!({
                "jsonrpc":"2.0", "id":"list-agent", "method":"ListTasks",
                "params":{}
            })));
        if let Some(source_header) = source_header {
            request = request.header("x-acteon-agent-source-context", source_header);
        }
        let listed: Value = request.send().await.unwrap().json().await.unwrap();
        assert_eq!(listed["result"]["totalSize"], expected_total, "{listed}");
        if expected_total == 1 {
            assert_eq!(listed["result"]["tasks"][0]["id"], task_id);
        }
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    webhook_task.abort();
}

#[tokio::test]
async fn official_streaming_rpc_enters_the_governed_runtime_and_closes_at_completion() {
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
    let response = client
        .post(server.rpc_endpoint())
        .bearer_auth("alice-secret")
        .header("a2a-version", "1.0")
        .json(&http_input(&json!({
            "jsonrpc":"2.0",
            "id":"stream-1",
            "method":"SendStreamingMessage",
            "params":{"message":message("official-stream")["message"]}
        })))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
    assert!(
        response.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    assert_eq!(response.headers()["a2a-version"], "1.0");
    assert!(
        response
            .headers()
            .contains_key("x-acteon-agent-source-context")
    );
    let body = tokio::time::timeout(Duration::from_secs(10), response.text())
        .await
        .unwrap()
        .unwrap();
    let frames = body
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert!(!frames.is_empty());
    assert_eq!(frames[0]["id"], "stream-1");
    assert!(frames[0].pointer("/result/task").is_some());
    assert!(
        frames[0]
            .pointer("/result/task/metadata/acteon_governed_execution")
            .is_none()
    );
    assert!(frames.iter().any(|frame| {
        frame.pointer("/result/statusUpdate/status/state") == Some(&json!("TASK_STATE_COMPLETED"))
            || frame.pointer("/result/task/status/state") == Some(&json!("TASK_STATE_COMPLETED"))
    }));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    webhook_task.abort();
}

#[tokio::test]
async fn official_task_subscription_starts_with_a_governed_durable_snapshot() {
    let (url, _, webhook_task) = webhook().await;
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
    let accepted = client
        .post(server.rpc_endpoint())
        .bearer_auth("alice-secret")
        .json(&http_input(&json!({
            "jsonrpc":"2.0", "id":"send-for-subscription", "method":"SendMessage",
            "params":{
                "message":message("official-subscribe")["message"],
                "configuration":{"returnImmediately":true}
            }
        })))
        .send()
        .await
        .unwrap();
    assert_eq!(accepted.status(), 200);
    let source = accepted.headers()["x-acteon-agent-source-context"]
        .to_str()
        .unwrap()
        .to_owned();
    let accepted: Value = accepted.json().await.unwrap();
    let task_id = accepted
        .pointer("/result/task/id")
        .unwrap()
        .as_str()
        .unwrap();
    let mut response = client
        .post(server.rpc_endpoint())
        .bearer_auth("alice-secret")
        .header("x-acteon-agent-source-context", source)
        .json(&http_input(&json!({
            "jsonrpc":"2.0", "id":"subscribe-1", "method":"SubscribeToTask",
            "params":{"id":task_id}
        })))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body = tokio::time::timeout(Duration::from_secs(2), async {
        let mut body = Vec::new();
        while !body.windows(2).any(|window| window == b"\n\n") {
            body.extend_from_slice(&response.chunk().await.unwrap().unwrap());
        }
        String::from_utf8(body).unwrap()
    })
    .await
    .unwrap();
    let frame = body
        .lines()
        .find_map(|line| line.strip_prefix("data: "))
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .unwrap();
    assert_eq!(frame["id"], "subscribe-1");
    assert_eq!(frame.pointer("/result/task/id"), Some(&json!(task_id)));
    assert!(
        frame
            .pointer("/result/task/metadata/acteon_governed_execution")
            .is_none()
    );
    webhook_task.abort();
}

#[tokio::test]
async fn governed_parent_handoff_creates_a_verified_child_and_requires_paired_headers() {
    let (url, calls, webhook_task) = webhook().await;
    let mut server = Server::start(&url, Some("notifier-secret"), "incident");
    let client = reqwest::Client::new();
    server.ready(&client).await;
    let (_, parent) = send_task(&server, &client, "parent-root").await;
    let permits = r#"[{"id":"alice-service","accepted_revision":1}]"#;

    let response = client
        .post(server.endpoint())
        .bearer_auth("alice-secret")
        .header("x-acteon-execution-context", &parent)
        .header("x-acteon-execution-permits", permits)
        .json(&http_input(&message("delegated-child")))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());

    for request in [
        client
            .post(server.endpoint())
            .bearer_auth("alice-secret")
            .header("x-acteon-execution-context", &parent),
        client
            .post(server.endpoint())
            .bearer_auth("alice-secret")
            .header("x-acteon-execution-permits", permits),
    ] {
        let response = request
            .json(&http_input(&message("unpaired-parent")))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 400, "{}", response.text().await.unwrap());
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    webhook_task.abort();
}

#[tokio::test]
async fn requester_observation_never_drives_work_and_agent_identity_requires_exact_job() {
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
    let (task, source) = send_task(&server, &client, "agent-job-one").await;
    let (other, other_source) = send_task(&server, &client, "agent-job-two").await;
    let endpoint = server.task_url(task["id"].as_str().unwrap());
    for (token, context, expected) in [
        ("alice-secret", None, 404),
        ("alice-secret", Some(other_source.as_str()), 404),
        ("observer-secret", Some(source.as_str()), 404),
        ("notifier-secret", Some(source.as_str()), 404),
        ("alice-secret", Some(source.as_str()), 200),
    ] {
        let mut request = client.get(&endpoint).bearer_auth(token);
        if let Some(context) = context {
            request = request.header("x-acteon-agent-source-context", context);
        }
        let response = request.send().await.unwrap();
        assert_eq!(
            response.status(),
            expected,
            "{}",
            response.text().await.unwrap()
        );
        if expected == 200 {
            let observed: Value = response.json().await.unwrap();
            assert_eq!(observed["id"], task["id"]);
            assert_eq!(observed["status"]["state"], "submitted");
        }
    }
    assert_ne!(task["id"], other["id"]);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    webhook_task.abort();
}
