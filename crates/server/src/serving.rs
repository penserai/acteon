//! One cancellation signal and deadline for HTTP, HTTPS and worker shutdown.

use std::{
    io,
    sync::{Arc, OnceLock},
    time::Duration,
};

use axum::{
    body::Body,
    extract::{Request, State},
    middleware::Next,
    response::Response,
};
use futures::StreamExt;
use tokio::{net::TcpListener, task::JoinSet, time::Instant};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

#[cfg(test)]
mod tests;

#[derive(Clone)]
pub struct Shutdown {
    inner: Arc<ShutdownState>,
}

struct ShutdownState {
    stop: CancellationToken,
    deadline: OnceLock<Instant>,
    grace: Duration,
}

impl Shutdown {
    #[must_use]
    pub fn new(grace: Duration) -> Self {
        Self {
            inner: Arc::new(ShutdownState {
                stop: CancellationToken::new(),
                deadline: OnceLock::new(),
                grace,
            }),
        }
    }

    /// Begin once. Repeated calls cannot extend the shutdown budget.
    pub fn begin(&self) {
        self.inner
            .deadline
            .get_or_init(|| Instant::now() + self.inner.grace);
        self.inner.stop.cancel();
    }

    pub async fn cancelled(&self) {
        self.inner.stop.cancelled().await;
    }

    /// Only valid after `begin` has been called or cancellation was observed.
    #[must_use]
    pub fn deadline(&self) -> Instant {
        *self.inner.deadline.get().expect("shutdown has begun")
    }

    #[must_use]
    pub fn remaining(&self) -> Duration {
        self.deadline().saturating_duration_since(Instant::now())
    }

    /// Wait for an owned task under the shared deadline, then abort and reap it.
    /// No detached task remains when this returns.
    pub async fn join(&self, mut task: tokio::task::JoinHandle<()>) {
        if tokio::time::timeout_at(self.deadline(), &mut task)
            .await
            .is_err()
        {
            task.abort();
            let _ = task.await;
            tracing::warn!("worker aborted at shared shutdown deadline");
        }
    }

    /// Drain tracked children, aborting and reaping any survivors at the deadline.
    pub async fn drain(&self, tasks: &mut JoinSet<()>) {
        if tokio::time::timeout_at(self.deadline(), async {
            while tasks.join_next().await.is_some() {}
        })
        .await
        .is_err()
        {
            tasks.abort_all();
            while tasks.join_next().await.is_some() {}
            tracing::warn!("tracked tasks exceeded shared shutdown deadline");
        }
    }
}

async fn finish_event_streams(
    State(shutdown): State<Shutdown>,
    request: Request,
    next: Next,
) -> Response {
    let response = next.run(request).await;
    if !response
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/event-stream"))
    {
        return response;
    }
    let (parts, body) = response.into_parts();
    let stream = body
        .into_data_stream()
        .take_until(shutdown.inner.stop.clone().cancelled_owned());
    Response::from_parts(parts, Body::from_stream(stream))
}

/// Stop accepting on cancellation, finish active requests within the shared
/// deadline, and abort/reap connections that cannot finish. SSE bodies terminate
/// cooperatively; TLS handshakes are tracked and cancelled before draining.
pub async fn serve(
    mut listener: TcpListener,
    app: axum::Router,
    tls: Option<Arc<rustls::ServerConfig>>,
    shutdown: Shutdown,
) -> io::Result<()> {
    let app = app.layer(axum::middleware::from_fn_with_state(
        shutdown.clone(),
        finish_event_streams,
    ));
    let acceptor = tls.map(tokio_rustls::TlsAcceptor::from);
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            () = shutdown.cancelled() => break,
            _ = connections.join_next(), if !connections.is_empty() => {},
            // Preserve Axum's retry/backoff for transient accept errors.
            accepted = axum::serve::Listener::accept(&mut listener) => {
                let (socket, address) = accepted;
                let app = app.clone();
                let shutdown = shutdown.clone();
                let acceptor = acceptor.clone();
                connections.spawn(async move {
                    if let Some(acceptor) = acceptor {
                        let handshake = tokio::select! {
                            biased;
                            () = shutdown.cancelled() => return,
                            result = tokio::time::timeout(Duration::from_secs(10), acceptor.accept(socket)) => result,
                        };
                        if let Ok(Ok(stream)) = handshake {
                            connection(stream, app, shutdown).await;
                        } else {
                            tracing::debug!(%address, "TLS handshake failed or timed out");
                        }
                    } else {
                        connection(socket, app, shutdown).await;
                    }
                });
            }
        }
    }
    drop(listener);
    shutdown.drain(&mut connections).await;
    Ok(())
}

async fn connection<T>(stream: T, app: axum::Router, shutdown: Shutdown)
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let service =
        hyper::service::service_fn(move |request: hyper::Request<hyper::body::Incoming>| {
            app.clone().oneshot(request)
        });
    let mut builder =
        hyper_util::server::conn::auto::Builder::new(hyper_util::rt::TokioExecutor::new());
    builder
        .http1()
        .timer(hyper_util::rt::TokioTimer::new())
        .header_read_timeout(Duration::from_secs(15));
    let connection =
        builder.serve_connection_with_upgrades(hyper_util::rt::TokioIo::new(stream), service);
    tokio::pin!(connection);
    let result = tokio::select! {
        result = &mut connection => result,
        () = shutdown.cancelled() => {
            connection.as_mut().graceful_shutdown();
            connection.await
        }
    };
    if let Err(error) = result {
        tracing::debug!(%error, "connection ended with error");
    }
}
