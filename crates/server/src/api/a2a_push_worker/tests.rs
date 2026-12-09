use super::*;
use acteon_core::{PushAuthentication, StreamEventType, Task, TaskState};
use acteon_secrets::{EnvironmentBinding, EnvironmentSecretProvider};
use acteon_state::{
    StateKey, StateStore,
    testing::faults::{FaultStore, FaultTiming, WriteOperation},
};
use acteon_state_memory::MemoryStateStore;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn mk_event(task_id: &str) -> StreamEvent {
    StreamEvent {
        id: uuid::Uuid::now_v7().to_string(),
        timestamp: chrono::Utc::now(),
        event_type: StreamEventType::TaskTransitioned {
            task_id: task_id.to_string(),
            from: TaskState::Submitted,
            to: TaskState::Working,
        },
        namespace: "agents".to_string(),
        tenant: "demo".to_string(),
        action_type: Some(A2A_TASK_ACTION_TYPE.to_string()),
        action_id: Some(task_id.to_string()),
    }
}

async fn save_config(store: &Arc<dyn StateStore>, c: &TaskPushNotificationConfig) {
    let engine = TaskEngine::new(Arc::clone(store));
    let scope = TaskScope::new(&c.namespace, &c.tenant);
    if engine.get_task(&scope, &c.task_id).await.unwrap().is_none() {
        engine
            .create_task(Task::new(&c.task_id, &c.namespace, &c.tenant))
            .await
            .unwrap();
    }
    engine
        .upsert_push_config(&scope, &c.task_id, c.clone())
        .await
        .unwrap();
}

async fn persist_transition(store: &Arc<dyn StateStore>, task_id: &str) -> StreamEvent {
    TaskEngine::new(Arc::clone(store))
        .transition_task(
            &TaskScope::new("agents", "demo"),
            task_id,
            TaskState::Working,
            None,
        )
        .await
        .unwrap();
    mk_event(task_id)
}

/// Mock that responds with `status` after a configurable delay,
/// counting hits and recording connections.
async fn start_mock_with_delay(status: u16, delay: Duration, hits: Arc<AtomicUsize>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let hits_inner = Arc::clone(&hits);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let _ = stream.read(&mut buf).await;
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                hits_inner.fetch_add(1, Ordering::Relaxed);
                let body = "{}";
                let response = format!(
                    "HTTP/1.1 {status} OK\r\n\
                     Content-Type: application/json\r\n\
                     Content-Length: {len}\r\n\
                     Connection: close\r\n\
                     \r\n{body}",
                    len = body.len(),
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    format!("http://{addr}")
}

async fn start_mock(status: u16, hits: Arc<AtomicUsize>) -> String {
    start_mock_with_delay(status, Duration::ZERO, hits).await
}

#[derive(Debug, PartialEq, Eq)]
struct CapturedDeliveryHeaders {
    token: Option<String>,
    authorization: Option<String>,
    delivery_id: String,
    sequence: String,
}

async fn start_header_capture_mock(captures: Arc<Mutex<Vec<CapturedDeliveryHeaders>>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let captures = Arc::clone(&captures);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let read = stream.read(&mut buf).await.unwrap();
                let request = String::from_utf8_lossy(&buf[..read]);
                let header = |name: &str| {
                    request.lines().find_map(|line| {
                        let (candidate, value) = line.split_once(':')?;
                        candidate
                            .eq_ignore_ascii_case(name)
                            .then(|| value.trim().to_owned())
                    })
                };
                captures.lock().await.push(CapturedDeliveryHeaders {
                    token: header("x-a2a-notification-token"),
                    authorization: header("authorization"),
                    delivery_id: header("x-acteon-delivery-id").unwrap(),
                    sequence: header("x-acteon-delivery-sequence").unwrap(),
                });
                let body = "{}";
                let response = format!(
                    "HTTP/1.1 200 OK\r\n\
                     Content-Type: application/json\r\n\
                     Content-Length: {len}\r\n\
                     Connection: close\r\n\
                     \r\n{body}",
                    len = body.len(),
                );
                stream.write_all(response.as_bytes()).await.unwrap();
                stream.shutdown().await.unwrap();
            });
        }
    });
    format!("http://{addr}")
}

/// Mock that returns `first_status` once, then `200` afterward.
/// Used for transient-retry tests.
async fn start_mock_first_then_ok(first_status: u16, hits: Arc<AtomicUsize>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut count = 0usize;
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            count += 1;
            hits.fetch_add(1, Ordering::Relaxed);
            let mut buf = vec![0u8; 8192];
            let _ = stream.read(&mut buf).await;
            let status = if count == 1 { first_status } else { 200 };
            let body = "{}";
            let response = format!(
                "HTTP/1.1 {status} OK\r\n\
                 Content-Type: application/json\r\n\
                 Content-Length: {len}\r\n\
                 Connection: close\r\n\
                 \r\n{body}",
                len = body.len(),
            );
            let _ = stream.write_all(response.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });
    format!("http://{addr}")
}

// The worker detaches delivery tasks, so joining its receive loop does
// not prove delivery completed. Wait for settlement before test teardown.
async fn wait_for_deliveries(metrics: &PushDeliveryMetrics, expected: u64) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while metrics.snapshot().deliveries_succeeded < expected {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("push deliveries did not settle before the deadline");
    assert_eq!(metrics.snapshot().deliveries_succeeded, expected);
}

#[test]
fn backoff_doubles_then_caps() {
    assert_eq!(backoff(0), Duration::from_secs(1));
    assert_eq!(backoff(1), Duration::from_secs(2));
    assert_eq!(backoff(2), Duration::from_secs(4));
    assert_eq!(backoff(10), MAX_BACKOFF);
    // Saturation: very large attempts must not panic.
    assert_eq!(backoff(usize::MAX), MAX_BACKOFF);
}

#[test]
fn is_transient_client_error_lists_408_425_429() {
    assert!(is_transient_client_error(
        reqwest::StatusCode::REQUEST_TIMEOUT
    ));
    assert!(is_transient_client_error(reqwest::StatusCode::TOO_EARLY));
    assert!(is_transient_client_error(
        reqwest::StatusCode::TOO_MANY_REQUESTS
    ));
    // Other 4xx must remain terminal.
    assert!(!is_transient_client_error(reqwest::StatusCode::BAD_REQUEST));
    assert!(!is_transient_client_error(
        reqwest::StatusCode::UNAUTHORIZED
    ));
    assert!(!is_transient_client_error(reqwest::StatusCode::FORBIDDEN));
    assert!(!is_transient_client_error(reqwest::StatusCode::NOT_FOUND));
    assert!(!is_transient_client_error(reqwest::StatusCode::CONFLICT));
    assert!(!is_transient_client_error(reqwest::StatusCode::GONE));
}

#[test]
fn callback_payload_is_an_official_stream_response() {
    let task = Task::new("task-1", "agents", "demo");
    let payload = project_push_payload(&task, &mk_event("task-1")).unwrap();
    assert_eq!(payload["statusUpdate"]["taskId"], "task-1");
    assert_eq!(
        payload["statusUpdate"]["status"]["state"],
        "TASK_STATE_WORKING"
    );
    assert!(payload.get("namespace").is_none());
    assert!(payload.get("tenant").is_none());
    assert!(payload.get("event_type").is_none());
}

#[tokio::test]
async fn worker_imports_legacy_standalone_configs_once() {
    let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let task = Task::new("legacy-task", "agents", "demo");
    let scope = TaskScope::new("agents", "demo");
    store
        .set(
            &StateKey::new("agents", "demo", KeyKind::A2aTask, &task.id),
            &serde_json::to_string(&task).unwrap(),
            None,
        )
        .await
        .unwrap();
    let config = TaskPushNotificationConfig::new(
        "legacy-config",
        &task.id,
        task.namespace.as_str(),
        task.tenant.as_str(),
        "https://example.com/hook",
    );
    let legacy_key = StateKey::new(
        task.namespace.as_str(),
        task.tenant.as_str(),
        KeyKind::A2aTaskPushConfig,
        config.storage_id(),
    );
    store
        .set(&legacy_key, &serde_json::to_string(&config).unwrap(), None)
        .await
        .unwrap();

    let http =
        acteon_http::GuardedClient::new(acteon_http::OutboundPolicy::default(), REQUEST_TIMEOUT)
            .unwrap();
    let (_tx, rx) = broadcast::channel::<StreamEvent>(8);
    let worker = PushDeliveryWorker::new(Arc::clone(&store), http, rx);
    let configs = worker
        .shared
        .load_configs("agents", "demo", "legacy-task")
        .await
        .unwrap();
    assert_eq!(configs.len(), 1);
    assert_eq!(configs[0].id, "legacy-config");
    assert!(
        TaskEngine::new(store)
            .push_config_migration_complete(&scope, "legacy-task")
            .await
            .unwrap()
    );
}

#[tokio::test(flavor = "current_thread", start_paused = false)]
async fn delivers_one_event_to_one_config() {
    let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let http = acteon_http::GuardedClient::new(
        acteon_http::OutboundPolicy {
            internal_hosts: vec!["127.0.0.1".into(), "localhost".into()],
        },
        REQUEST_TIMEOUT,
    )
    .unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let url = start_mock(200, Arc::clone(&hits)).await;
    let cfg = TaskPushNotificationConfig::new("cfg-1", "task-1", "agents", "demo", &url);
    save_config(&store, &cfg).await;
    let (tx, rx) = broadcast::channel::<StreamEvent>(8);
    let metrics = Arc::new(PushDeliveryMetrics::default());
    let worker =
        PushDeliveryWorker::with_metrics(Arc::clone(&store), http, rx, Arc::clone(&metrics))
            .with_ssrf_enforcement(false);
    let handle = tokio::spawn(worker.run());
    tx.send(persist_transition(&store, "task-1").await).unwrap();
    wait_for_deliveries(&metrics, 1).await;
    drop(tx);
    let _ = handle.await;
    assert_eq!(hits.load(Ordering::Relaxed), 1, "expected one POST");
}

#[tokio::test]
async fn committed_acknowledgement_survives_lost_response_and_worker_replacement() {
    let memory: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let faults = Arc::new(FaultStore::new(memory));
    let store: Arc<dyn StateStore> = faults.clone();
    let hits = Arc::new(AtomicUsize::new(0));
    let url = start_mock(200, Arc::clone(&hits)).await;
    let cfg =
        TaskPushNotificationConfig::new("cfg-lost-ack", "task-lost-ack", "agents", "demo", &url);
    save_config(&store, &cfg).await;
    persist_transition(&store, "task-lost-ack").await;
    faults
        .fail_after_matches(
            KeyKind::A2aTask,
            WriteOperation::CompareAndSwap,
            FaultTiming::After,
            1,
        )
        .unwrap();

    let http = acteon_http::GuardedClient::new(
        acteon_http::OutboundPolicy {
            internal_hosts: vec!["127.0.0.1".into()],
        },
        REQUEST_TIMEOUT,
    )
    .unwrap();
    let (_tx, rx) = broadcast::channel::<StreamEvent>(8);
    let first =
        PushDeliveryWorker::new(Arc::clone(&store), http.clone(), rx).with_ssrf_enforcement(false);
    first
        .shared
        .drain_callback(
            "agents".into(),
            "demo".into(),
            "task-lost-ack".into(),
            "cfg-lost-ack".into(),
        )
        .await;
    assert_eq!(faults.consumed(), 1, "the committed ACK response was lost");
    assert_eq!(hits.load(Ordering::Relaxed), 1);

    let (_tx, rx) = broadcast::channel::<StreamEvent>(8);
    let replacement =
        PushDeliveryWorker::new(Arc::clone(&store), http, rx).with_ssrf_enforcement(false);
    replacement
        .shared
        .drain_callback(
            "agents".into(),
            "demo".into(),
            "task-lost-ack".into(),
            "cfg-lost-ack".into(),
        )
        .await;
    assert_eq!(
        hits.load(Ordering::Relaxed),
        1,
        "replacement must observe the committed cursor and avoid redelivery"
    );
}

#[tokio::test]
async fn credential_rotation_applies_only_to_subsequent_callback_events() {
    let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let captures = Arc::new(Mutex::new(Vec::new()));
    let url = start_header_capture_mock(Arc::clone(&captures)).await;
    let mut cfg =
        TaskPushNotificationConfig::new("cfg-rotation", "task-rotation", "agents", "demo", &url);
    cfg.token = Some("notification-token-v1".into());
    cfg.authentication = Some(PushAuthentication {
        schemes: vec!["Bearer".into()],
        credentials: Some("callback-credential-v1".into()),
        credentials_ref: None,
    });
    save_config(&store, &cfg).await;
    persist_transition(&store, "task-rotation").await;

    let http = acteon_http::GuardedClient::new(
        acteon_http::OutboundPolicy {
            internal_hosts: vec!["127.0.0.1".into()],
        },
        REQUEST_TIMEOUT,
    )
    .unwrap();
    let (_tx, rx) = broadcast::channel::<StreamEvent>(8);
    let worker = PushDeliveryWorker::new(Arc::clone(&store), http, rx).with_ssrf_enforcement(false);
    worker
        .shared
        .drain_callback(
            "agents".into(),
            "demo".into(),
            "task-rotation".into(),
            "cfg-rotation".into(),
        )
        .await;

    cfg.token = Some("notification-token-v2".into());
    cfg.authentication = Some(PushAuthentication {
        schemes: vec!["Bearer".into()],
        credentials: Some("callback-credential-v2".into()),
        credentials_ref: None,
    });
    cfg.updated_at += chrono::Duration::seconds(1);
    let scope = TaskScope::new("agents", "demo");
    let engine = TaskEngine::new(Arc::clone(&store));
    engine
        .upsert_push_config(&scope, "task-rotation", cfg)
        .await
        .unwrap();
    engine
        .transition_task(&scope, "task-rotation", TaskState::Completed, None)
        .await
        .unwrap();
    worker
        .shared
        .drain_callback(
            "agents".into(),
            "demo".into(),
            "task-rotation".into(),
            "cfg-rotation".into(),
        )
        .await;

    let captures = captures.lock().await;
    assert_eq!(captures.len(), 2);
    assert_eq!(captures[0].token.as_deref(), Some("notification-token-v1"));
    assert_eq!(
        captures[0].authorization.as_deref(),
        Some("Bearer callback-credential-v1")
    );
    assert_eq!(captures[0].sequence, "1");
    assert_eq!(captures[1].token.as_deref(), Some("notification-token-v2"));
    assert_eq!(
        captures[1].authorization.as_deref(),
        Some("Bearer callback-credential-v2")
    );
    assert_eq!(captures[1].sequence, "2");
    assert_ne!(captures[0].delivery_id, captures[1].delivery_id);
}

#[tokio::test]
async fn delivery_request_carries_stable_identity_headers() {
    let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let http =
        acteon_http::GuardedClient::new(acteon_http::OutboundPolicy::default(), REQUEST_TIMEOUT)
            .unwrap();
    let (_tx, rx) = broadcast::channel::<StreamEvent>(8);
    let worker = PushDeliveryWorker::new(store, http, rx);
    let config = TaskPushNotificationConfig::new(
        "cfg-1",
        "task-1",
        "agents",
        "demo",
        "https://callbacks.example/hook",
    );
    let request = worker
        .shared
        .build_request(
            &config,
            &serde_json::json!({"statusUpdate": {}}),
            "0199d789-6900-7e03-8b2d-211e0bcbe296",
            7,
        )
        .await
        .unwrap()
        .build()
        .unwrap();
    assert_eq!(
        request.headers()["x-acteon-delivery-id"],
        "0199d789-6900-7e03-8b2d-211e0bcbe296"
    );
    assert_eq!(request.headers()["x-acteon-delivery-sequence"], "7");
}

#[tokio::test]
async fn delivery_resolves_host_owned_references_only_at_request_build() {
    let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let http =
        acteon_http::GuardedClient::new(acteon_http::OutboundPolicy::default(), REQUEST_TIMEOUT)
            .unwrap();
    let (_tx, rx) = broadcast::channel::<StreamEvent>(8);
    let provider = EnvironmentSecretProvider::new([EnvironmentBinding {
        key: "callbacks/test".into(),
        variable: "PATH".into(),
        version: Some("v1".into()),
        namespace: "agents".into(),
        tenant: "demo".into(),
        purposes: vec![
            "a2a.callback.token".into(),
            "a2a.callback.authorization".into(),
        ],
        audiences: vec!["https://callbacks.example/hook".into()],
    }])
    .unwrap();
    let mut resolver = SecretResolver::new();
    resolver
        .register("environment", Arc::new(provider))
        .unwrap();
    let worker = PushDeliveryWorker::new(store, http, rx).with_secret_resolver(Arc::new(resolver));
    let mut config = TaskPushNotificationConfig::new(
        "cfg-1",
        "task-1",
        "agents",
        "demo",
        "https://callbacks.example/hook",
    );
    config.token_ref = Some(SecretRef::new("environment", "callbacks/test").with_version("v1"));
    config.authentication = Some(acteon_core::PushAuthentication {
        schemes: vec!["Bearer".into()],
        credentials: None,
        credentials_ref: Some(SecretRef::new("environment", "callbacks/test").with_version("v1")),
    });
    let request = worker
        .shared
        .build_request(&config, &serde_json::json!({}), "event-1", 1)
        .await
        .unwrap()
        .build()
        .unwrap();
    assert_eq!(
        request.headers()["x-a2a-notification-token"],
        std::env::var("PATH").unwrap()
    );
    assert!(request.headers()["x-a2a-notification-token"].is_sensitive());
    assert!(request.headers()[reqwest::header::AUTHORIZATION].is_sensitive());
    assert!(
        !serde_json::to_string(&config)
            .unwrap()
            .contains(&std::env::var("PATH").unwrap())
    );
}

#[tokio::test(flavor = "current_thread", start_paused = false)]
async fn ignores_non_a2a_events() {
    let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let http = acteon_http::GuardedClient::new(
        acteon_http::OutboundPolicy {
            internal_hosts: vec!["127.0.0.1".into(), "localhost".into()],
        },
        REQUEST_TIMEOUT,
    )
    .unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let url = start_mock(200, Arc::clone(&hits)).await;
    let cfg = TaskPushNotificationConfig::new("cfg-1", "task-1", "agents", "demo", &url);
    save_config(&store, &cfg).await;
    let (tx, rx) = broadcast::channel::<StreamEvent>(8);
    let worker = PushDeliveryWorker::new(store, http, rx).with_ssrf_enforcement(false);
    let handle = tokio::spawn(worker.run());
    let mut ev = mk_event("task-1");
    ev.action_type = Some("webhook".to_string());
    tx.send(ev).unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    drop(tx);
    let _ = handle.await;
    assert_eq!(
        hits.load(Ordering::Relaxed),
        0,
        "must not deliver non-A2A events"
    );
}

#[tokio::test(flavor = "current_thread", start_paused = false)]
async fn skips_when_no_configs_registered() {
    let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let http = acteon_http::GuardedClient::new(
        acteon_http::OutboundPolicy {
            internal_hosts: vec!["127.0.0.1".into(), "localhost".into()],
        },
        REQUEST_TIMEOUT,
    )
    .unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let _url = start_mock(200, Arc::clone(&hits)).await;
    let (tx, rx) = broadcast::channel::<StreamEvent>(8);
    let worker = PushDeliveryWorker::new(store, http, rx).with_ssrf_enforcement(false);
    let handle = tokio::spawn(worker.run());
    tx.send(mk_event("task-1")).unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    drop(tx);
    let _ = handle.await;
    assert_eq!(hits.load(Ordering::Relaxed), 0);
}

#[tokio::test(flavor = "current_thread", start_paused = false)]
async fn fan_outs_to_multiple_configs_for_same_task() {
    let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let http = acteon_http::GuardedClient::new(
        acteon_http::OutboundPolicy {
            internal_hosts: vec!["127.0.0.1".into(), "localhost".into()],
        },
        REQUEST_TIMEOUT,
    )
    .unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let url = start_mock(200, Arc::clone(&hits)).await;
    for n in 0..3 {
        let cfg =
            TaskPushNotificationConfig::new(format!("cfg-{n}"), "task-1", "agents", "demo", &url);
        save_config(&store, &cfg).await;
    }
    let (tx, rx) = broadcast::channel::<StreamEvent>(8);
    let metrics = Arc::new(PushDeliveryMetrics::default());
    let worker =
        PushDeliveryWorker::with_metrics(Arc::clone(&store), http, rx, Arc::clone(&metrics))
            .with_ssrf_enforcement(false);
    let handle = tokio::spawn(worker.run());
    tx.send(persist_transition(&store, "task-1").await).unwrap();
    wait_for_deliveries(&metrics, 3).await;
    drop(tx);
    let _ = handle.await;
    assert_eq!(
        hits.load(Ordering::Relaxed),
        3,
        "expected one POST per registered config"
    );
}

#[tokio::test(flavor = "current_thread", start_paused = false)]
async fn does_not_retry_on_non_transient_4xx() {
    let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let http = acteon_http::GuardedClient::new(
        acteon_http::OutboundPolicy {
            internal_hosts: vec!["127.0.0.1".into(), "localhost".into()],
        },
        REQUEST_TIMEOUT,
    )
    .unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let url = start_mock(404, Arc::clone(&hits)).await;
    let cfg = TaskPushNotificationConfig::new("cfg-1", "task-1", "agents", "demo", &url);
    save_config(&store, &cfg).await;
    let metrics = Arc::new(PushDeliveryMetrics::default());
    let (tx, rx) = broadcast::channel::<StreamEvent>(8);
    let worker =
        PushDeliveryWorker::with_metrics(Arc::clone(&store), http, rx, Arc::clone(&metrics))
            .with_ssrf_enforcement(false);
    let handle = tokio::spawn(worker.run());
    tx.send(persist_transition(&store, "task-1").await).unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await;
    drop(tx);
    let _ = handle.await;
    assert_eq!(
        hits.load(Ordering::Relaxed),
        1,
        "a non-transient 4xx (404) must not be retried"
    );
    let snap = metrics.snapshot();
    assert_eq!(snap.deliveries_terminal, 1);
    assert_eq!(snap.deliveries_succeeded, 0);
    // A terminal failure must land a DLQ entry so an operator
    // can observe it through `/v1/a2a/.../push-dlq`.
    assert_eq!(snap.dlq_writes, 1);
    assert_eq!(snap.dlq_write_failures, 0);
    let dlq_entries = TaskEngine::new(Arc::clone(&store))
        .list_push_dead_letters(&TaskScope::new("agents", "demo"), "task-1")
        .await
        .unwrap();
    assert_eq!(dlq_entries.len(), 1, "expected one durable dead letter");
    let row = &dlq_entries[0];
    assert_eq!(row.failure_kind, DlqFailureKind::Terminal);
    assert_eq!(row.config_id, "cfg-1");
    assert_eq!(row.task_id, "task-1");
    // Attempts is the count of `post_once` calls — exactly 1 on
    // a terminal classification (no retry).
    assert_eq!(row.attempts, 1);
    // `last_error` carries the HTTP status snapshot.
    assert!(
        row.last_error.contains("404"),
        "last_error should carry the status: {}",
        row.last_error
    );
}

/// Adversarial review #3: a 429 must be retried, not terminally
/// rejected — that was the bug.
#[tokio::test(flavor = "current_thread", start_paused = false)]
async fn retries_on_429_rate_limited() {
    let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let http = acteon_http::GuardedClient::new(
        acteon_http::OutboundPolicy {
            internal_hosts: vec!["127.0.0.1".into(), "localhost".into()],
        },
        REQUEST_TIMEOUT,
    )
    .unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let url = start_mock_first_then_ok(429, Arc::clone(&hits)).await;
    let cfg = TaskPushNotificationConfig::new("cfg-1", "task-1", "agents", "demo", &url);
    save_config(&store, &cfg).await;
    let metrics = Arc::new(PushDeliveryMetrics::default());
    let (tx, rx) = broadcast::channel::<StreamEvent>(8);
    let worker =
        PushDeliveryWorker::with_metrics(Arc::clone(&store), http, rx, Arc::clone(&metrics))
            .with_ssrf_enforcement(false);
    let handle = tokio::spawn(worker.run());
    tx.send(persist_transition(&store, "task-1").await).unwrap();
    // First attempt 429, BASE_BACKOFF=1s, then success. Observe the
    // durable outcome instead of assuming a loaded runner's timing.
    wait_for_deliveries(&metrics, 1).await;
    drop(tx);
    let _ = handle.await;
    assert_eq!(
        hits.load(Ordering::Relaxed),
        2,
        "429 must trigger a retry and reach the second mock response"
    );
    let snap = metrics.snapshot();
    assert_eq!(snap.deliveries_succeeded, 1);
    assert_eq!(snap.deliveries_terminal, 0);
}

/// Exhausted transient retries (MAX_DELIVERY_ATTEMPTS of 5xx)
/// must land a DLQ entry tagged `Exhausted` with the full
/// attempt count. Polls the state store rather than sleeping
/// the full ~3s retry cycle to keep the test fast on success.
#[tokio::test(flavor = "current_thread", start_paused = false)]
async fn exhausted_retries_write_a_dlq_entry() {
    let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let http = acteon_http::GuardedClient::new(
        acteon_http::OutboundPolicy {
            internal_hosts: vec!["127.0.0.1".into(), "localhost".into()],
        },
        REQUEST_TIMEOUT,
    )
    .unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    // Every request returns 503 (transient) — the worker burns
    // through all retries and gives up.
    let url = start_mock(503, Arc::clone(&hits)).await;
    let cfg = TaskPushNotificationConfig::new("cfg-x", "task-x", "agents", "demo", &url);
    save_config(&store, &cfg).await;
    let metrics = Arc::new(PushDeliveryMetrics::default());
    let (tx, rx) = broadcast::channel::<StreamEvent>(8);
    let worker =
        PushDeliveryWorker::with_metrics(Arc::clone(&store), http, rx, Arc::clone(&metrics))
            .with_ssrf_enforcement(false);
    let handle = tokio::spawn(worker.run());
    tx.send(persist_transition(&store, "task-x").await).unwrap();
    // Poll for the DLQ row. The retry cycle is 3 attempts +
    // (1s + 2s) backoff, so allow up to ~5s.
    let dlq_row = loop {
        let entries = TaskEngine::new(Arc::clone(&store))
            .list_push_dead_letters(&TaskScope::new("agents", "demo"), "task-x")
            .await
            .unwrap();
        if !entries.is_empty() {
            break entries.into_iter().next().unwrap();
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        if metrics.snapshot().deliveries_exhausted > 0 {
            // Worker is done but DLQ row not yet visible —
            // give it one more tick to flush.
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    drop(tx);
    let _ = handle.await;
    assert_eq!(dlq_row.failure_kind, DlqFailureKind::Exhausted);
    assert_eq!(dlq_row.config_id, "cfg-x");
    assert_eq!(dlq_row.task_id, "task-x");
    // Exhausted entries record the full attempt count.
    assert_eq!(dlq_row.attempts, MAX_DELIVERY_ATTEMPTS as u32);
    let snap = metrics.snapshot();
    assert_eq!(snap.deliveries_exhausted, 1);
    assert_eq!(snap.dlq_writes, 1);
    assert_eq!(snap.dlq_write_failures, 0);
}

/// The production-default SSRF guard fails before network I/O and the
/// failure is committed in the same Task envelope as the event.
#[tokio::test]
async fn ssrf_guard_dead_letters_durable_claim_without_network_io() {
    let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let http = acteon_http::GuardedClient::new(
        acteon_http::OutboundPolicy {
            internal_hosts: vec!["127.0.0.1".into(), "localhost".into()],
        },
        REQUEST_TIMEOUT,
    )
    .unwrap();
    let cfg = TaskPushNotificationConfig::new(
        "cfg-s",
        "task-s",
        "agents",
        "demo",
        "http://127.0.0.1:9/hook",
    );
    save_config(&store, &cfg).await;
    persist_transition(&store, "task-s").await;
    let metrics = Arc::new(PushDeliveryMetrics::default());
    let (_tx, rx) = broadcast::channel::<StreamEvent>(8);
    let worker =
        PushDeliveryWorker::with_metrics(Arc::clone(&store), http, rx, Arc::clone(&metrics));
    worker
        .shared
        .drain_callback(
            "agents".into(),
            "demo".into(),
            "task-s".into(),
            "cfg-s".into(),
        )
        .await;
    let snap = metrics.snapshot();
    assert_eq!(snap.deliveries_ssrf_blocked, 1);
    assert_eq!(snap.deliveries_terminal, 1);
    assert_eq!(snap.deliveries_exhausted, 0);
    let dlq = TaskEngine::new(Arc::clone(&store))
        .list_push_dead_letters(&TaskScope::new("agents", "demo"), "task-s")
        .await
        .unwrap();
    assert_eq!(dlq.len(), 1, "the refused delivery must land in the DLQ");
    let row = &dlq[0];
    assert_eq!(row.failure_kind, DlqFailureKind::Terminal);
    assert!(
        row.last_error.contains("SSRF"),
        "DLQ entry should name the SSRF guard: {}",
        row.last_error
    );
}

#[tokio::test]
async fn recovery_page_repairs_a_missed_broadcast() {
    let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let http =
        acteon_http::GuardedClient::new(acteon_http::OutboundPolicy::default(), REQUEST_TIMEOUT)
            .unwrap();
    let cfg = TaskPushNotificationConfig::new(
        "cfg-recovery",
        "task-recovery",
        "agents",
        "demo",
        "http://127.0.0.1:9/hook",
    );
    save_config(&store, &cfg).await;
    persist_transition(&store, "task-recovery").await;
    store
        .delete(&StateKey::new(
            "agents",
            "demo",
            KeyKind::A2aPushReady,
            "task-recovery",
        ))
        .await
        .unwrap();
    let (_tx, rx) = broadcast::channel::<StreamEvent>(8);
    let worker = PushDeliveryWorker::new(Arc::clone(&store), http, rx);

    worker.shared.recover_task_page(None).await.unwrap();

    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let entries = TaskEngine::new(Arc::clone(&store))
                .list_push_dead_letters(&TaskScope::new("agents", "demo"), "task-recovery")
                .await
                .unwrap();
            if entries.len() == 1 {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("recovery did not drain the durable event");
}

#[tokio::test]
async fn ready_index_recovers_work_without_a_broadcast() {
    let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let http =
        acteon_http::GuardedClient::new(acteon_http::OutboundPolicy::default(), REQUEST_TIMEOUT)
            .unwrap();
    let cfg = TaskPushNotificationConfig::new(
        "cfg-ready",
        "task-ready",
        "agents",
        "demo",
        "http://127.0.0.1:9/hook",
    );
    save_config(&store, &cfg).await;
    persist_transition(&store, "task-ready").await;
    let (_tx, rx) = broadcast::channel::<StreamEvent>(8);
    let worker = PushDeliveryWorker::new(Arc::clone(&store), http, rx);

    worker.shared.recover_ready_page(None).await.unwrap();

    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let entries = TaskEngine::new(Arc::clone(&store))
                .list_push_dead_letters(&TaskScope::new("agents", "demo"), "task-ready")
                .await
                .unwrap();
            if entries.len() == 1 {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("ready index did not drain the durable event");
}

/// Adversarial review #1: a slow webhook on one tenant must not
/// block deliveries on another tenant. Two events fire roughly
/// at the same time; the fast one must complete long before the
/// slow one.
#[tokio::test(flavor = "current_thread", start_paused = false)]
async fn slow_webhook_does_not_starve_other_tenants() {
    let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let http = acteon_http::GuardedClient::new(
        acteon_http::OutboundPolicy {
            internal_hosts: vec!["127.0.0.1".into(), "localhost".into()],
        },
        REQUEST_TIMEOUT,
    )
    .unwrap();
    let fast_hits = Arc::new(AtomicUsize::new(0));
    let slow_hits = Arc::new(AtomicUsize::new(0));
    let fast = start_mock_with_delay(200, Duration::ZERO, Arc::clone(&fast_hits)).await;
    // 2 seconds is long enough to make a sequential worker
    // blatantly fail the timing assertion below.
    let slow = start_mock_with_delay(200, Duration::from_secs(2), Arc::clone(&slow_hits)).await;
    let slow_cfg =
        TaskPushNotificationConfig::new("slow-cfg", "task-slow", "agents", "demo", &slow);
    let fast_cfg =
        TaskPushNotificationConfig::new("fast-cfg", "task-fast", "agents", "demo", &fast);
    save_config(&store, &slow_cfg).await;
    save_config(&store, &fast_cfg).await;
    let (tx, rx) = broadcast::channel::<StreamEvent>(16);
    let worker = PushDeliveryWorker::new(Arc::clone(&store), http, rx).with_ssrf_enforcement(false);
    let handle = tokio::spawn(worker.run());
    // Slow event first, fast event right behind. A sequential
    // worker would only reach the fast event after the slow
    // one's 2s delay finished.
    tx.send(persist_transition(&store, "task-slow").await)
        .unwrap();
    tx.send(persist_transition(&store, "task-fast").await)
        .unwrap();
    let start = Instant::now();
    // Poll for the fast hit. It must land well before the slow
    // delay completes (2s).
    while fast_hits.load(Ordering::Relaxed) == 0 && start.elapsed() < Duration::from_secs(1) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        fast_hits.load(Ordering::Relaxed),
        1,
        "fast tenant's POST must land within 1s even while the slow tenant's POST is in flight",
    );
    // Now let the slow tenant complete and tear the worker down.
    tokio::time::sleep(Duration::from_millis(2_300)).await;
    drop(tx);
    let _ = handle.await;
    assert_eq!(slow_hits.load(Ordering::Relaxed), 1);
}

/// Adversarial review #4: a burst of events for the same task
/// must not produce a `scan_keys` per event. The cache folds
/// them into (ideally) a single scan within the TTL window.
#[tokio::test(flavor = "current_thread", start_paused = false)]
async fn config_cache_collapses_burst_to_single_scan() {
    let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let http = acteon_http::GuardedClient::new(
        acteon_http::OutboundPolicy {
            internal_hosts: vec!["127.0.0.1".into(), "localhost".into()],
        },
        REQUEST_TIMEOUT,
    )
    .unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let url = start_mock(200, Arc::clone(&hits)).await;
    let cfg = TaskPushNotificationConfig::new("cfg-1", "task-1", "agents", "demo", &url);
    save_config(&store, &cfg).await;
    let metrics = Arc::new(PushDeliveryMetrics::default());
    let (tx, rx) = broadcast::channel::<StreamEvent>(64);
    let worker =
        PushDeliveryWorker::with_metrics(Arc::clone(&store), http, rx, Arc::clone(&metrics))
            .with_ssrf_enforcement(false);
    let handle = tokio::spawn(worker.run());
    let wake = persist_transition(&store, "task-1").await;
    // Fire 20 duplicate wake-ups for one durable event in a tight burst.
    // Fenced claims must collapse them to one delivery.
    for _ in 0..20 {
        tx.send(wake.clone()).unwrap();
    }
    // Wait for the deliveries to settle.
    tokio::time::sleep(Duration::from_millis(400)).await;
    drop(tx);
    let _ = handle.await;
    assert_eq!(hits.load(Ordering::Relaxed), 1);
    let snap = metrics.snapshot();
    assert_eq!(snap.events_dispatched, 20);
    // The cache may produce a couple of redundant scans because
    // concurrent dispatch tasks race the cache lock — but it
    // must be *vastly* less than the event count.
    assert!(
        snap.state_store_scans <= 4,
        "expected the burst to fold into a few scans (≤4); got {}",
        snap.state_store_scans
    );
}

/// Counter sanity: a successful delivery bumps the right
/// counters and leaves the others untouched.
#[tokio::test(flavor = "current_thread", start_paused = false)]
async fn metrics_count_success_and_attempts() {
    let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
    let http = acteon_http::GuardedClient::new(
        acteon_http::OutboundPolicy {
            internal_hosts: vec!["127.0.0.1".into(), "localhost".into()],
        },
        REQUEST_TIMEOUT,
    )
    .unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let url = start_mock(200, Arc::clone(&hits)).await;
    let cfg = TaskPushNotificationConfig::new("cfg-1", "task-1", "agents", "demo", &url);
    save_config(&store, &cfg).await;
    let metrics = Arc::new(PushDeliveryMetrics::default());
    let (tx, rx) = broadcast::channel::<StreamEvent>(8);
    let worker =
        PushDeliveryWorker::with_metrics(Arc::clone(&store), http, rx, Arc::clone(&metrics))
            .with_ssrf_enforcement(false);
    let handle = tokio::spawn(worker.run());
    tx.send(persist_transition(&store, "task-1").await).unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    drop(tx);
    let _ = handle.await;
    let snap = metrics.snapshot();
    assert_eq!(snap.events_dispatched, 1);
    assert_eq!(snap.deliveries_attempted, 1);
    assert_eq!(snap.deliveries_succeeded, 1);
    assert_eq!(snap.deliveries_terminal, 0);
    assert_eq!(snap.deliveries_exhausted, 0);
    // Cache should record at least one scan (the cold path).
    assert!(snap.state_store_scans >= 1);
}
