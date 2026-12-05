use super::*;
use axum::{
    response::sse::{Event, Sse},
    routing::get,
};
use std::{
    convert::Infallible,
    sync::atomic::{AtomicUsize, Ordering},
};
use tokio::{io::AsyncReadExt, net::TcpStream};

struct TestServer {
    url: String,
    address: std::net::SocketAddr,
    client: reqwest::Client,
    shutdown: Shutdown,
    task: tokio::task::JoinHandle<io::Result<()>>,
}

impl TestServer {
    async fn start(app: axum::Router, tls: bool, http2: bool, grace: Duration) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let client = reqwest::Client::builder().timeout(Duration::from_secs(3));
        let client = if http2 {
            client.http2_prior_knowledge()
        } else {
            client.http1_only()
        };
        let (tls_config, client) = if tls {
            let rcgen::CertifiedKey { cert, signing_key } =
                rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
            let client = client.add_root_certificate(
                reqwest::Certificate::from_pem(cert.pem().as_bytes()).unwrap(),
            );
            let mut config = rustls::ServerConfig::builder_with_provider(Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.der().clone()],
                rustls::pki_types::PrivatePkcs8KeyDer::from(signing_key.serialize_der()).into(),
            )
            .unwrap();
            config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
            (Some(Arc::new(config)), client)
        } else {
            (None, client)
        };
        let shutdown = Shutdown::new(grace);
        let task = tokio::spawn(serve(listener, app, tls_config, shutdown.clone()));
        let scheme = if tls { "https" } else { "http" };
        Self {
            url: format!("{scheme}://localhost:{}", address.port()),
            address,
            client: client.build().unwrap(),
            shutdown,
            task,
        }
    }

    async fn finished(self) {
        tokio::time::timeout(Duration::from_secs(3), self.task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(
            TcpStream::connect(self.address).await.is_err(),
            "listener must be closed"
        );
    }
}

struct Dropped(Arc<AtomicUsize>);
impl Drop for Dropped {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn http_and_https_finish_active_requests() {
    for (tls, http2) in [(false, false), (false, true), (true, false), (true, true)] {
        let ready = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let app = axum::Router::new().route(
            "/work",
            get({
                let ready = ready.clone();
                let release = release.clone();
                move || {
                    let ready = ready.clone();
                    let release = release.clone();
                    async move {
                        ready.notify_one();
                        release.notified().await;
                        "finished"
                    }
                }
            }),
        );
        let server = TestServer::start(app, tls, http2, Duration::from_secs(1)).await;
        let client = server.client.clone();
        let url = format!("{}/work", server.url);
        let request =
            tokio::spawn(
                async move { client.get(url).send().await.unwrap().text().await.unwrap() },
            );
        tokio::time::timeout(Duration::from_secs(3), ready.notified())
            .await
            .unwrap();
        server.shutdown.begin();
        release.notify_one();
        assert_eq!(request.await.unwrap(), "finished");
        server.finished().await;
    }
}

#[tokio::test]
async fn http_and_https_terminate_live_sse_and_release_body_guards() {
    for (tls, http2) in [(false, false), (false, true), (true, false), (true, true)] {
        let dropped = Arc::new(AtomicUsize::new(0));
        let app = axum::Router::new().route(
            "/stream",
            get({
                let dropped = dropped.clone();
                move || {
                    let guard = Dropped(dropped.clone());
                    async move {
                        let stream = futures::stream::once(async {
                            Ok::<_, Infallible>(Event::default().data("ready"))
                        })
                        .chain(futures::stream::pending())
                        .map(move |event| {
                            let _keep = &guard;
                            event
                        });
                        Sse::new(stream)
                    }
                }
            }),
        );
        let server = TestServer::start(app, tls, http2, Duration::from_secs(1)).await;
        let mut response = server
            .client
            .get(format!("{}/stream", server.url))
            .send()
            .await
            .unwrap();
        assert!(response.chunk().await.unwrap().is_some());
        server.shutdown.begin();
        assert!(response.text().await.unwrap().is_empty());
        server.finished().await;
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn deadline_aborts_and_reaps_stalled_http_and_https_requests() {
    for (tls, http2) in [(false, false), (false, true), (true, false), (true, true)] {
        let ready = Arc::new(tokio::sync::Notify::new());
        let dropped = Arc::new(AtomicUsize::new(0));
        let app = axum::Router::new().route(
            "/stalled",
            get({
                let ready = ready.clone();
                let dropped = dropped.clone();
                move || {
                    let ready = ready.clone();
                    let guard = Dropped(dropped.clone());
                    async move {
                        let _guard = guard;
                        ready.notify_one();
                        std::future::pending::<String>().await
                    }
                }
            }),
        );
        let server = TestServer::start(app, tls, http2, Duration::from_millis(50)).await;
        let client = server.client.clone();
        let url = format!("{}/stalled", server.url);
        let request = tokio::spawn(async move { client.get(url).send().await });
        tokio::time::timeout(Duration::from_secs(3), ready.notified())
            .await
            .unwrap();
        server.shutdown.begin();
        server.finished().await;
        assert!(request.await.unwrap().is_err());
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn shutdown_closes_incomplete_tls_handshakes() {
    let server =
        TestServer::start(axum::Router::new(), true, false, Duration::from_millis(50)).await;
    let mut socket = TcpStream::connect(server.address).await.unwrap();
    tokio::task::yield_now().await;
    server.shutdown.begin();
    server.finished().await;
    let result = tokio::time::timeout(Duration::from_secs(1), socket.read(&mut [0; 1]))
        .await
        .unwrap();
    assert!(matches!(result, Ok(0) | Err(_)));
}

#[tokio::test(start_paused = true)]
async fn workers_share_one_deadline_and_repeated_signals_cannot_extend_it() {
    let shutdown = Shutdown::new(Duration::from_secs(5));
    let dropped = Arc::new(AtomicUsize::new(0));
    let mut tasks = Vec::new();
    for _ in 0..3 {
        let guard = Dropped(dropped.clone());
        tasks.push(tokio::spawn(async move {
            let _guard = guard;
            std::future::pending::<()>().await;
        }));
    }
    shutdown.begin();
    let started = Instant::now();
    let deadline = shutdown.deadline();
    for task in tasks {
        shutdown.join(task).await;
        shutdown.begin();
    }
    assert_eq!(shutdown.deadline(), deadline);
    assert_eq!(started.elapsed(), Duration::from_secs(5));
    assert_eq!(dropped.load(Ordering::SeqCst), 3);
}
