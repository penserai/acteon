use super::*;

#[tokio::test]
#[cfg(feature = "redis")]
#[ignore = "requires ACTEON_GOVERNANCE_REDIS_URL; retained service replacement contract"]
#[allow(clippy::too_many_lines)]
async fn redis_service_replacement_recovers_old_tasks_and_routes_new_work_to_the_new_binding() {
    use acteon_governance::AuthorityCoordinator;
    let (url, calls, webhook_task) = webhook().await;
    let (backend, settings) = redis_state();
    let store: Arc<dyn acteon_state::StateStore> =
        Arc::new(acteon_state_redis::RedisStateStore::new(&settings).unwrap());
    let mut server = Server::configured(
        &url,
        Some("notifier-secret"),
        "incident",
        true,
        "human",
        &backend,
    );
    let client = reqwest::Client::new();
    server.ready(&client).await;
    let coordinator = AuthorityCoordinator::connect(store, "prod", "acme")
        .await
        .unwrap();
    let old_digest = coordinator.snapshot().await.unwrap().agent_registry["notifier"]
        .qualification
        .bindings["notify"]
        .clone();
    let (completed_task, completed_source) =
        send_task(&server, &client, "completed-before-replacement").await;
    let completed = await_completed(&server, &client, completed_task["id"].as_str().unwrap()).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.restart(false);
    server.ready(&client).await;
    let (queued_task, _) = send_task(&server, &client, "queued-before-replacement").await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    server.replace_service_and_retain(&old_digest, true);
    server.ready(&client).await;
    let replacement = coordinator.snapshot().await.unwrap();
    let registry = &replacement.agent_registry["notifier"];
    assert_eq!(registry.qualification.revision, 2);
    let new_digest = &registry.qualification.bindings["notify"];
    assert_ne!(new_digest, &old_digest);

    let response = client
        .get(server.task_url(queued_task["id"].as_str().unwrap()))
        .bearer_auth("alice-secret")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
    let retained: Value = response.json().await.unwrap();
    assert!(matches!(
        retained["status"]["state"].as_str(),
        Some("submitted" | "working")
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let roots_before_replay = coordinator.snapshot().await.unwrap().roots.len();
    let (replayed, replayed_source) =
        send_task(&server, &client, "completed-before-replacement").await;
    assert_eq!(replayed["id"], completed_task["id"]);
    assert_eq!(replayed_source, completed_source);
    assert_eq!(
        replayed["metadata"]["acteon_governed_execution"]["binding_digest"],
        old_digest
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        coordinator.snapshot().await.unwrap().roots.len(),
        roots_before_replay
    );
    let mut altered = message("completed-before-replacement");
    altered["message"]["parts"][0]["text"] = json!("Different work under the same ID");
    let response = client
        .post(server.endpoint())
        .bearer_auth("alice-secret")
        .json(&http_input(&altered))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 409);
    assert_eq!(
        coordinator.snapshot().await.unwrap().roots.len(),
        roots_before_replay
    );
    let response = client
        .post(format!(
            "{}/stop",
            server.task_url(queued_task["id"].as_str().unwrap())
        ))
        .bearer_auth("alice-secret")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
    let stopped: Value = response.json().await.unwrap();
    assert_eq!(stopped["task"]["id"], queued_task["id"]);
    assert_eq!(stopped["future_starts_blocked"], true);

    let (new_task, _) = send_task(&server, &client, "after-replacement").await;
    assert_ne!(new_task["id"], completed_task["id"]);
    assert_ne!(new_task["id"], queued_task["id"]);
    assert_eq!(
        new_task["metadata"]["acteon_governed_execution"]["binding_digest"],
        *new_digest
    );
    let new_completed = await_completed(&server, &client, new_task["id"].as_str().unwrap()).await;
    assert_eq!(new_completed["id"], new_task["id"]);
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    server.remove_service_and_retain_current(new_digest);
    server.ready(&client).await;
    let retained_observation = client
        .get(server.task_url(completed_task["id"].as_str().unwrap()))
        .bearer_auth("alice-secret")
        .header("x-acteon-agent-source-context", &completed_source)
        .send()
        .await
        .unwrap();
    assert_eq!(
        retained_observation.status(),
        200,
        "{}",
        retained_observation.text().await.unwrap()
    );
    for (message_id, expected_id) in [
        ("completed-before-replacement", &completed_task["id"]),
        ("after-replacement", &new_task["id"]),
    ] {
        let (replayed, _) = send_task(&server, &client, message_id).await;
        assert_eq!(&replayed["id"], expected_id);
    }
    let response = client
        .post(server.endpoint())
        .bearer_auth("alice-secret")
        .json(&http_input(&message("fresh-after-removal")))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    server.restart(true);
    server.ready(&client).await;
    let response = client
        .get(server.task_url(queued_task["id"].as_str().unwrap()))
        .bearer_auth("alice-secret")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
    assert!(matches!(
        response.json::<Value>().await.unwrap()["status"]["state"].as_str(),
        Some("submitted" | "working")
    ));
    let recovered = await_completed(&server, &client, completed_task["id"].as_str().unwrap()).await;
    assert_eq!(recovered["artifacts"], completed["artifacts"]);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    webhook_task.abort();
}

#[tokio::test]
async fn invalid_messages_are_bad_requests_and_missing_work_is_not_found() {
    let (url, calls, webhook_task) = webhook().await;
    let mut server = Server::start(&url, Some("notifier-secret"), "incident");
    let client = reqwest::Client::new();
    server.ready(&client).await;
    for request in [
        json!({"message":{"role":"user","messageId":"empty","parts":[]}}),
        json!({"message":{"role":"user","messageId":"continuation","taskId":"unaccepted","parts":[{"kind":"text","text":"Continue"}]}}),
    ] {
        let response = client
            .post(server.endpoint())
            .bearer_auth("alice-secret")
            .json(&http_input(&request))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 400);
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert_eq!(
            response.json::<Value>().await.unwrap()["error"],
            "invalid_agent_service_request"
        );
    }
    let response = client
        .get(server.task_url(&uuid::Uuid::new_v4().to_string()))
        .bearer_auth("alice-secret")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 404);
    assert_eq!(
        response.json::<Value>().await.unwrap()["error"],
        "service_task_unavailable"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    webhook_task.abort();
}

#[tokio::test]
#[cfg(feature = "redis")]
#[ignore = "requires ACTEON_GOVERNANCE_REDIS_URL; isolated prefix and actual lost HTTP response"]
async fn redis_restart_preserves_uncertain_delivery_without_resend_or_released_capacity() {
    use acteon_governance::{AttemptStatus, AuthorityCoordinator};
    let (url, calls, webhook_task) = response_lost_webhook().await;
    let (backend, settings) = redis_state();
    let store: Arc<dyn acteon_state::StateStore> =
        Arc::new(acteon_state_redis::RedisStateStore::new(&settings).unwrap());
    let mut server = Server::configured(
        &url,
        Some("notifier-secret"),
        "incident",
        true,
        "human",
        &backend,
    );
    let client = reqwest::Client::new();
    server.ready(&client).await;
    let (accepted, _) = send_task(&server, &client, "response-lost").await;
    let coordinator = AuthorityCoordinator::connect(store, "prod", "acme")
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let state = coordinator.snapshot().await.unwrap();
            if state
                .starts
                .values()
                .any(|start| start.status == AttemptStatus::Uncertain)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let response = client
        .post(format!(
            "{}/stop",
            server.task_url(accepted["id"].as_str().unwrap())
        ))
        .bearer_auth("alice-secret")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let stopped: Value = response.json().await.unwrap();
    assert_eq!(stopped["future_starts_blocked"], true);
    assert_eq!(stopped["task"]["status"]["state"], "working");
    server.restart(true);
    server.ready(&client).await;
    // Observe multiple driver ticks after restart; neither reads nor replay resend.
    for _ in 0..12 {
        let response = client
            .get(server.task_url(accepted["id"].as_str().unwrap()))
            .bearer_auth("alice-secret")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let task = response.json::<Value>().await.unwrap();
        assert_eq!(task["status"]["state"], "working");
        assert_eq!(task["artifacts"].as_array().map_or(0, Vec::len), 0);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let (replayed, _) = send_task(&server, &client, "response-lost").await;
    assert_eq!(replayed["id"], accepted["id"]);
    let retained = coordinator.snapshot().await.unwrap();
    assert_eq!(retained.starts.len(), 1);
    assert_eq!(
        retained.starts.values().next().unwrap().status,
        AttemptStatus::Uncertain
    );
    assert_eq!(retained.roots.len(), 2);
    assert!(retained.roots[accepted["id"].as_str().unwrap()].cancelled);
    assert!(
        retained
            .roots
            .values()
            .all(|root| root.active_attempts == 1)
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    webhook_task.abort();
}

#[tokio::test]
#[cfg(feature = "redis")]
#[ignore = "requires ACTEON_GOVERNANCE_REDIS_URL; isolated corrupt projection contract"]
async fn redis_corrupt_projection_reports_unavailable_without_hiding_or_starting_work() {
    let (url, calls, webhook_task) = webhook().await;
    let (backend, settings) = redis_state();
    let store: Arc<dyn acteon_state::StateStore> =
        Arc::new(acteon_state_redis::RedisStateStore::new(&settings).unwrap());
    let mut server = Server::configured(
        &url,
        Some("notifier-secret"),
        "incident",
        false,
        "human",
        &backend,
    );
    let client = reqwest::Client::new();
    server.ready(&client).await;
    let (accepted, _) = send_task(&server, &client, "corrupt-projection").await;
    let id = accepted["id"].as_str().unwrap();
    let key = acteon_state::StateKey::new("prod", "acme", acteon_state::KeyKind::A2aTask, id);
    let original = store.get(&key).await.unwrap().unwrap();
    store
        .set(&key, "private backend corruption", None)
        .await
        .unwrap();
    let response = client
        .get(server.task_url(id))
        .bearer_auth("alice-secret")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 503);
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(
        response.json::<Value>().await.unwrap(),
        json!({"error":"agent_services_unavailable"})
    );
    store.set(&key, &original, None).await.unwrap();
    let response = client
        .get(server.task_url(id))
        .bearer_auth("alice-secret")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.json::<Value>().await.unwrap()["status"]["state"],
        "submitted"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    webhook_task.abort();
}

#[tokio::test]
async fn native_sdk_observes_exact_agent_job_and_cors_exposes_host_receipt() {
    let (url, calls, webhook_task) = webhook().await;
    let mut server = Server::configured(
        &url,
        Some("notifier-secret"),
        "incident",
        false,
        "agent",
        &json!({"backend":"memory"}),
    );
    let http = reqwest::Client::new();
    server.ready(&http).await;
    let client = acteon_client::ActeonClient::builder(&server.url)
        .api_key("alice-secret")
        .build()
        .unwrap();
    let message = acteon_core::TaskMessage::text(
        "sdk-original",
        acteon_core::TaskRole::User,
        "Notify incident owner",
    );
    let receipt = client
        .agent_service_send_message("notifier", &message)
        .await
        .unwrap();
    let saved = serde_json::to_string(&receipt).unwrap();
    let mut restored: acteon_client::AgentServiceReceipt = serde_json::from_str(&saved).unwrap();
    restored.task.id = "model-mutated-task-data".into();
    let task = client.agent_service_get_task(&restored).await.unwrap();
    assert_eq!(task.id, receipt.task_id());
    assert_eq!(task.status.state, acteon_core::TaskState::Submitted);
    let stopped = client.agent_service_stop_task(&restored).await.unwrap();
    assert!(stopped.future_starts_blocked);
    assert!(stopped.cancellation_confirmed);
    assert_eq!(stopped.task.id, receipt.task_id());
    assert_eq!(stopped.task.status.state, acteon_core::TaskState::Canceled);
    let repeated = client.agent_service_stop_task(&restored).await.unwrap();
    assert!(repeated.future_starts_blocked);
    assert_eq!(repeated.task.id, receipt.task_id());
    let response = http
        .post(server.endpoint())
        .bearer_auth("alice-secret")
        .header("origin", "https://console.example")
        .json(&http_input(&serde_json::json!({"message":message})))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.headers()["access-control-allow-origin"],
        "https://console.example"
    );
    let exposed = response.headers()["access-control-expose-headers"]
        .to_str()
        .unwrap();
    assert!(exposed.contains("x-acteon-agent-source-context"));
    assert!(exposed.contains("a2a-version"));
    assert_eq!(
        response.headers()["x-acteon-agent-source-context"],
        receipt.source_context()
    );
    let preflight = http
        .request(reqwest::Method::OPTIONS, server.task_url(receipt.task_id()))
        .header("origin", "https://console.example")
        .header("access-control-request-method", "GET")
        .header(
            "access-control-request-headers",
            "authorization,x-acteon-agent-source-context",
        )
        .send()
        .await
        .unwrap();
    assert!(preflight.status().is_success());
    assert_eq!(
        preflight.headers()["access-control-allow-origin"],
        "https://console.example"
    );
    let outsider = http
        .get(server.task_url(receipt.task_id()))
        .bearer_auth("observer-secret")
        .header("x-acteon-agent-source-context", receipt.source_context())
        .send()
        .await
        .unwrap();
    assert_eq!(
        outsider.status(),
        404,
        "opaque reference does not replace original private authentication"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    webhook_task.abort();
}

#[tokio::test]
async fn requester_stop_requires_original_job_provenance_and_never_starts_effects() {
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
    let (task, source) = send_task(&server, &client, "stop-original").await;
    let (_, other_source) = send_task(&server, &client, "stop-other").await;
    let url = format!("{}/stop", server.task_url(task["id"].as_str().unwrap()));
    for (token, context, expected) in [
        ("alice-secret", None, 404),
        ("alice-secret", Some(other_source.as_str()), 404),
        ("observer-secret", Some(source.as_str()), 404),
        ("notifier-secret", Some(source.as_str()), 404),
        ("alice-secret", Some(source.as_str()), 200),
        ("alice-secret", Some(source.as_str()), 200),
    ] {
        let mut request = client.post(&url).bearer_auth(token);
        if let Some(context) = context {
            request = request.header("x-acteon-agent-source-context", context);
        }
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), expected);
        assert_eq!(response.headers()["cache-control"], "no-store");
        if expected == 200 {
            let body: Value = response.json().await.unwrap();
            assert_eq!(body["future_starts_blocked"], true);
            assert_eq!(body["cancellation_confirmed"], true);
            assert_eq!(body["task"]["id"], task["id"]);
            assert_eq!(body["task"]["status"]["state"], "canceled");
        }
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    webhook_task.abort();
}

#[tokio::test]
#[cfg(feature = "redis")]
#[ignore = "requires ACTEON_GOVERNANCE_REDIS_URL; isolated durable requester stop contract"]
async fn redis_restart_does_not_start_stopped_queued_service_work() {
    let (url, calls, webhook_task) = webhook().await;
    let (backend, settings) = redis_state();
    let store: Arc<dyn acteon_state::StateStore> =
        Arc::new(acteon_state_redis::RedisStateStore::new(&settings).unwrap());
    let mut server = Server::configured(
        &url,
        Some("notifier-secret"),
        "incident",
        false,
        "agent",
        &backend,
    );
    let client = reqwest::Client::new();
    server.ready(&client).await;
    let (task, source) = send_task(&server, &client, "stopped-before-restart").await;
    let stop_url = format!("{}/stop", server.task_url(task["id"].as_str().unwrap()));
    let response = client
        .post(&stop_url)
        .bearer_auth("alice-secret")
        .header("x-acteon-agent-source-context", &source)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let stopped: Value = response.json().await.unwrap();
    assert_eq!(stopped["future_starts_blocked"], true);
    server.restart(true);
    server.ready(&client).await;
    // Observe twelve independent recovery ticks and repeat the same control.
    for _ in 0..12 {
        let response = client
            .post(&stop_url)
            .bearer_auth("alice-secret")
            .header("x-acteon-agent-source-context", &source)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let stopped: Value = response.json().await.unwrap();
        assert_eq!(stopped["future_starts_blocked"], true);
        assert_eq!(stopped["task"]["id"], task["id"]);
        assert_eq!(stopped["task"]["status"]["state"], "canceled");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let coordinator = acteon_governance::AuthorityCoordinator::connect(store, "prod", "acme")
        .await
        .unwrap();
    let snapshot = coordinator.snapshot().await.unwrap();
    assert!(snapshot.roots[task["id"].as_str().unwrap()].cancelled);
    assert!(snapshot.starts.is_empty());
    assert!(
        snapshot
            .roots
            .values()
            .all(|root| root.active_attempts == 0 && root.spent_units == 0)
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    webhook_task.abort();
}

#[tokio::test]
#[cfg(feature = "redis")]
#[ignore = "requires ACTEON_GOVERNANCE_REDIS_URL; isolated registry retirement contract"]
async fn redis_registry_retirement_blocks_admission_and_republication_without_hiding_history() {
    use acteon_governance::{AuthorityChange, AuthorityCoordinator};
    let (url, calls, webhook_task) = webhook().await;
    let (backend, settings) = redis_state();
    let store: Arc<dyn acteon_state::StateStore> =
        Arc::new(acteon_state_redis::RedisStateStore::new(&settings).unwrap());
    let mut server = Server::configured(
        &url,
        Some("notifier-secret"),
        "incident",
        false,
        "agent",
        &backend,
    );
    let client = reqwest::Client::new();
    server.ready(&client).await;
    let coordinator = AuthorityCoordinator::connect(store, "prod", "acme")
        .await
        .unwrap();
    let before = coordinator.snapshot().await.unwrap();
    let record = &before.agent_registry["notifier"];
    assert_eq!(record.qualification.revision, 1);
    assert!(!record.retired);
    let (task, source) = send_task(&server, &client, "registry-retired-job").await;
    coordinator
        .change(
            "operator-registry-retirement",
            AuthorityChange::RetireAgentRegistry {
                agent: record.qualification.agent.clone(),
                expected_revision: 1,
            },
            "operator",
            "reviewed registry withdrawal",
        )
        .await
        .unwrap();
    let before_denied = coordinator.snapshot().await.unwrap();
    let response = client
        .post(server.endpoint())
        .bearer_auth("alice-secret")
        .json(&http_input(&message("new-after-retirement")))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
    let after_denied = coordinator.snapshot().await.unwrap();
    assert_eq!(before_denied.roots.len(), after_denied.roots.len());
    assert!(after_denied.starts.is_empty());
    let response = client
        .get(server.task_url(task["id"].as_str().unwrap()))
        .bearer_auth("alice-secret")
        .header("x-acteon-agent-source-context", source)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.json::<Value>().await.unwrap()["id"], task["id"]);
    server.restart(true);
    server.rejected_startup().await;
    assert!(
        server
            .log()
            .contains("registry qualification retired or replaced"),
        "{}",
        server.log()
    );
    assert!(coordinator.snapshot().await.unwrap().agent_registry["notifier"].retired);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    webhook_task.abort();
}
