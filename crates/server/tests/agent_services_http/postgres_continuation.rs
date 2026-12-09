use super::*;

#[tokio::test]
async fn enabled_driver_executes_once_and_requester_observes_real_result() {
    let (url, calls, webhook_task) = webhook().await;
    let mut server = Server::configured(
        &url,
        Some("notifier-secret"),
        "incident",
        true,
        "human",
        &json!({"backend":"memory"}),
    );
    let client = reqwest::Client::new();
    server.ready(&client).await;
    let (task, source) = send_task(&server, &client, "driver-job").await;
    let completed = await_completed(&server, &client, task["id"].as_str().unwrap()).await;
    assert_eq!(completed["artifacts"].as_array().unwrap().len(), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let (replayed, replayed_source) = send_task(&server, &client, "driver-job").await;
    assert_eq!(replayed["id"], task["id"]);
    assert_eq!(source, replayed_source);
    for token in ["observer-secret", "notifier-secret"] {
        let response = client
            .get(server.task_url(task["id"].as_str().unwrap()))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 404);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    webhook_task.abort();
}

#[tokio::test]
async fn driver_reaches_new_work_across_multiple_retained_acceptance_pages() {
    let (url, calls, webhook_task) = webhook().await;
    let mut server = Server::configured(
        &url,
        Some("notifier-secret"),
        "incident",
        true,
        "human",
        &json!({"backend":"memory"}),
    );
    let client = reqwest::Client::new();
    server.ready(&client).await;
    // The driver has a four-candidate page budget and two execution slots.
    // Retained completed acceptances must not stop later cursor traversal.
    for i in 0..13 {
        let (task, _) = send_task(&server, &client, &format!("paged-driver-job-{i}")).await;
        await_completed(&server, &client, task["id"].as_str().unwrap()).await;
    }
    assert_eq!(calls.load(Ordering::SeqCst), 13);
    let (replayed, _) = send_task(&server, &client, "paged-driver-job-0").await;
    let observed = await_completed(&server, &client, replayed["id"].as_str().unwrap()).await;
    assert_eq!(observed["status"]["state"], "completed");
    assert_eq!(calls.load(Ordering::SeqCst), 13);
    webhook_task.abort();
}

#[tokio::test]
#[cfg(feature = "redis")]
#[ignore = "requires ACTEON_GOVERNANCE_REDIS_URL; two real HTTPS servers sharing Redis"]
#[allow(clippy::too_many_lines)]
async fn redis_two_server_peer_cancel_survives_source_restart_as_a_durable_restriction() {
    let (state, redis_config) = redis_state();
    let store = Arc::new(acteon_state_redis::RedisStateStore::new(&redis_config).unwrap());
    two_server_peer_cancel_restart_contract(state, store).await;
}

#[tokio::test]
#[cfg(feature = "postgres")]
#[ignore = "requires DATABASE_URL; two real HTTPS servers sharing PostgreSQL"]
async fn postgres_two_server_peer_cancel_survives_source_restart_as_a_durable_restriction() {
    let config = acteon_state_postgres::PostgresConfig {
        url: std::env::var("DATABASE_URL").expect("set DATABASE_URL"),
        table_prefix: format!("peer_lifecycle_{}_", uuid::Uuid::new_v4().simple()),
        ..Default::default()
    };
    let state = json!({
        "backend":"postgres",
        "url":config.url,
        "prefix":config.table_prefix,
    });
    let store = Arc::new(
        acteon_state_postgres::PostgresStateStore::new(config.clone())
            .await
            .unwrap(),
    );
    let contract =
        std::panic::AssertUnwindSafe(two_server_peer_cancel_restart_contract(state, store))
            .catch_unwind()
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
    if let Err(payload) = contract {
        std::panic::resume_unwind(payload);
    }
}

#[tokio::test]
#[cfg(feature = "redis")]
#[ignore = "requires ACTEON_GOVERNANCE_REDIS_URL; two real HTTPS servers sharing Redis"]
async fn redis_two_server_peer_continuation_survives_source_restart() {
    let (state, redis_config) = redis_state();
    let store = Arc::new(acteon_state_redis::RedisStateStore::new(&redis_config).unwrap());
    two_server_peer_continuation_contract(state, store).await;
}

#[tokio::test]
#[cfg(feature = "postgres")]
#[ignore = "requires DATABASE_URL; two real HTTPS servers sharing PostgreSQL"]
async fn postgres_two_server_peer_continuation_survives_source_restart() {
    let config = acteon_state_postgres::PostgresConfig {
        url: std::env::var("DATABASE_URL").expect("set DATABASE_URL"),
        table_prefix: format!("peer_continue_{}_", uuid::Uuid::new_v4().simple()),
        ..Default::default()
    };
    let state = json!({"backend":"postgres","url":config.url,"prefix":config.table_prefix});
    let store = Arc::new(
        acteon_state_postgres::PostgresStateStore::new(config.clone())
            .await
            .unwrap(),
    );
    let contract =
        std::panic::AssertUnwindSafe(two_server_peer_continuation_contract(state, store))
            .catch_unwind()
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
    if let Err(payload) = contract {
        std::panic::resume_unwind(payload);
    }
}

#[tokio::test]
#[cfg(feature = "redis")]
#[ignore = "requires ACTEON_GOVERNANCE_REDIS_URL; two authenticated HTTPS servers and verifier"]
async fn redis_two_server_peer_authorization_survives_restart_denial_revocation_and_response_loss()
{
    let (state, redis_config) = redis_state();
    let store = Arc::new(acteon_state_redis::RedisStateStore::new(&redis_config).unwrap());
    two_server_peer_authorization_contract(state, store).await;
}

#[tokio::test]
#[cfg(feature = "postgres")]
#[ignore = "requires DATABASE_URL; two authenticated HTTPS servers and verifier"]
async fn postgres_two_server_peer_authorization_survives_restart_denial_revocation_and_response_loss()
 {
    let config = acteon_state_postgres::PostgresConfig {
        url: std::env::var("DATABASE_URL").expect("set DATABASE_URL"),
        table_prefix: format!("peer_authorize_{}_", uuid::Uuid::new_v4().simple()),
        ..Default::default()
    };
    let state = json!({"backend":"postgres","url":config.url,"prefix":config.table_prefix});
    let store = Arc::new(
        acteon_state_postgres::PostgresStateStore::new(config.clone())
            .await
            .unwrap(),
    );
    let contract =
        std::panic::AssertUnwindSafe(two_server_peer_authorization_contract(state, store))
            .catch_unwind()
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
    if let Err(payload) = contract {
        std::panic::resume_unwind(payload);
    }
}

#[tokio::test]
#[cfg(feature = "redis")]
#[ignore = "requires ACTEON_GOVERNANCE_REDIS_URL; two real HTTPS servers and post-commit response loss"]
#[allow(clippy::too_many_lines)]
async fn redis_peer_cancel_response_loss_survives_restart_without_redelivery() {
    let (webhook_url, calls, webhook_task) = webhook().await;
    let (state, redis_config) = redis_state();
    let store = acteon_state_redis::RedisStateStore::new(&redis_config).unwrap();
    let notifier_port = reserve_port();
    let resolver_port = reserve_port();
    let proxy_port = reserve_port();
    assert_eq!(
        [notifier_port, resolver_port, proxy_port]
            .into_iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        3
    );
    let credential_hashes = [
        acteon_server::auth::api_key::hash_api_key("alice-secret"),
        acteon_server::auth::api_key::hash_api_key("notifier-secret"),
        acteon_server::auth::api_key::hash_api_key("resolver-secret"),
    ];
    let client = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .build()
        .unwrap();
    let mut resolver = PeerMeshServer::start(
        resolver_port,
        notifier_port,
        proxy_port,
        &webhook_url,
        &state,
        &credential_hashes,
        true,
        false,
    );
    resolver.ready(&client).await;
    let proxy = ResponseLossProxy::start(proxy_port, resolver.url.clone(), true).await;
    proxy.ready(&client).await;
    let mut notifier = PeerMeshServer::start(
        notifier_port,
        notifier_port,
        proxy_port,
        &webhook_url,
        &state,
        &credential_hashes,
        true,
        false,
    );
    let resolver_config: toml::Value =
        toml::from_str(&fs::read_to_string(resolver.directory.join("acteon.toml")).unwrap())
            .unwrap();
    let notifier_config: toml::Value =
        toml::from_str(&fs::read_to_string(notifier.directory.join("acteon.toml")).unwrap())
            .unwrap();
    assert_eq!(
        resolver_config["execution_authority"],
        notifier_config["execution_authority"]
    );
    publish_peer_cards(&store, &resolver_config).await;
    notifier.ready(&client).await;

    let response = client
        .post(format!(
            "{}/a2a/agents/notifier/v1/message:send",
            notifier.url
        ))
        .bearer_auth("alice-secret")
        .json(&http_input(&message("response-loss-root")))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
    let root: Value = response.json().await.unwrap();
    let peer_base = format!(
        "{}/a2a/agents/notifier/v1/tasks/{}/peers",
        notifier.url,
        root["id"].as_str().unwrap()
    );
    let response = client
        .post(format!("{peer_base}/resolver/resolve/message:send"))
        .bearer_auth("notifier-secret")
        .json(&http_input(&message("response-loss-child")))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
    let peer: Value = response.json().await.unwrap();
    assert_eq!(peer["status"]["state"], "accepted");
    let task_id = peer["status"]["task"]["id"].as_str().unwrap();
    let submission = peer["submission_id"].as_str().unwrap();
    let cancel_url = format!("{peer_base}/resolver/resolve/submissions/{submission}:cancel");

    let response = client
        .post(&cancel_url)
        .bearer_auth("notifier-secret")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
    let uncertain: Value = response.json().await.unwrap();
    assert_eq!(uncertain["status"]["state"], "uncertain");
    assert_eq!(proxy.state.stop_deliveries.load(Ordering::SeqCst), 1);
    assert_eq!(proxy.state.task_observations.load(Ordering::SeqCst), 0);
    let committed = proxy.state.committed_stop.lock().unwrap().clone().unwrap();
    assert_eq!(committed["future_starts_blocked"], true);
    assert_eq!(committed["task"]["id"], task_id);
    assert_eq!(committed["task"]["status"]["state"], "canceled");
    assert_eq!(committed["cancellation_confirmed"], true);
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    let cancellation_id = uncertain["cancellation_id"].clone();
    notifier.restart();
    notifier.ready(&client).await;
    let response = client
        .post(&cancel_url)
        .bearer_auth("notifier-secret")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
    let replayed: Value = response.json().await.unwrap();
    assert_eq!(replayed["cancellation_id"], cancellation_id);
    assert_eq!(replayed["status"]["state"], "reconciled");
    assert_eq!(replayed["status"]["task"]["id"], task_id);
    assert_eq!(replayed["status"]["task"]["status"]["state"], "canceled");
    assert_eq!(proxy.state.stop_deliveries.load(Ordering::SeqCst), 1);
    assert_eq!(proxy.state.task_observations.load(Ordering::SeqCst), 1);
    assert_eq!(
        proxy
            .state
            .conditional_task_observations
            .load(Ordering::SeqCst),
        1
    );
    assert_eq!(
        proxy.state.not_modified_observations.load(Ordering::SeqCst),
        0
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    webhook_task.abort();
}

#[tokio::test]
#[cfg(feature = "redis")]
#[ignore = "requires ACTEON_GOVERNANCE_REDIS_URL; real server restart with isolated StateStore prefix"]
async fn redis_restart_recovers_queued_work_without_requester_resubmission_and_keeps_known_result()
{
    let (url, calls, webhook_task) = webhook().await;
    let (backend, _) = redis_state();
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
    let (task, source) = send_task(&server, &client, "persisted-before-restart").await;
    assert_eq!(task["status"]["state"], "submitted");
    let response = client
        .get(server.task_url(task["id"].as_str().unwrap()))
        .bearer_auth("alice-secret")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    server.restart(true);
    server.ready(&client).await;
    let completed = await_completed(&server, &client, task["id"].as_str().unwrap()).await;
    assert_eq!(completed["id"], task["id"]);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.restart(true);
    server.ready(&client).await;
    let recovered = await_completed(&server, &client, task["id"].as_str().unwrap()).await;
    assert_eq!(recovered["artifacts"], completed["artifacts"]);
    let (replayed, replayed_source) = send_task(&server, &client, "persisted-before-restart").await;
    assert_eq!(replayed["id"], task["id"]);
    assert_eq!(source, replayed_source);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    // Observe accepted work after role offboarding. A GET cannot gain dispatch.
    let path = server.directory.join("auth.toml");
    let auth = fs::read_to_string(&path)
        .unwrap()
        .replace("authority_revision = 1", "authority_revision = 2")
        .replacen("role = \"executor\"", "role = \"viewer\"", 1);
    fs::write(path, auth).unwrap();
    server.restart(true);
    server.ready(&client).await;
    let observed = await_completed(&server, &client, task["id"].as_str().unwrap()).await;
    assert_eq!(observed["id"], task["id"]);
    let response = client
        .post(server.endpoint())
        .bearer_auth("alice-secret")
        .json(&http_input(&message("new-offboarded-job")))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    webhook_task.abort();
}

#[tokio::test]
#[cfg(feature = "redis")]
#[ignore = "requires ACTEON_GOVERNANCE_REDIS_URL; lost hint index with canonical audit recovery"]
async fn redis_agent_audit_recovers_acceptance_after_hint_index_loss() {
    use acteon_gateway::agent_runtime::ACCEPTANCE_KIND;
    let (url, calls, webhook_task) = webhook().await;
    let (backend, settings) = redis_state();
    let store = acteon_state_redis::RedisStateStore::new(&settings).unwrap();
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
    let (task, _) = send_task(&server, &client, "lost-acceptance-index").await;
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let kind = KeyKind::Custom(ACCEPTANCE_KIND.into());
    assert_eq!(
        store
            .scan_hint_keys_page("prod", "acme", kind.clone(), None, 1)
            .await
            .unwrap()
            .entries
            .len(),
        1
    );
    let mut connection = redis::Client::open(settings.url.as_str())
        .unwrap()
        .get_multiplexed_async_connection()
        .await
        .unwrap();
    // Deliberately remove only this test prefix's derived ordered index.
    let deleted: usize = redis::cmd("DEL")
        .arg(format!(
            "{}:__state_ordered__:prod:acme:{ACCEPTANCE_KIND}",
            settings.prefix
        ))
        .query_async(&mut connection)
        .await
        .unwrap();
    assert_eq!(deleted, 1);
    assert!(
        store
            .scan_hint_keys_page("prod", "acme", kind.clone(), None, 1)
            .await
            .unwrap()
            .entries
            .is_empty()
    );
    let path = server.directory.join("acteon.toml");
    let mut config: toml::Value = toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    let driver = config["execution_authority"]["agent_driver"]
        .as_table_mut()
        .unwrap();
    driver.insert("scan_audit_interval_ms".into(), toml::Value::Integer(100));
    driver.insert("scan_batch_size".into(), toml::Value::Integer(256));
    driver.insert("scan_max_pages".into(), toml::Value::Integer(64));
    fs::write(path, toml::to_string(&config).unwrap()).unwrap();
    server.restart(true);
    server.ready(&client).await;
    let completed = await_completed(&server, &client, task["id"].as_str().unwrap()).await;
    assert_eq!(completed["id"], task["id"]);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        store
            .scan_hint_keys_page("prod", "acme", kind, None, 1)
            .await
            .unwrap()
            .entries
            .len(),
        1
    );
    server.restart(true);
    server.ready(&client).await;
    let recovered = await_completed(&server, &client, task["id"].as_str().unwrap()).await;
    assert_eq!(recovered["artifacts"], completed["artifacts"]);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    webhook_task.abort();
}
