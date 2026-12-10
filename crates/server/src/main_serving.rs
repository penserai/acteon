//! Static catalog bootstrapping, TLS server config, and graceful shutdown helpers
//! extracted from `main.rs`.

use std::sync::Arc;
use std::time::Duration;

use tracing::{info, warn};

use acteon_gateway::Gateway;
use acteon_server::config::ActeonConfig;

/// Bootstrap static templates and static quotas from configured manifest/policy
/// files and spawn their file watchers if enabled.
pub(crate) async fn bootstrap_static_catalogs(
    config: &ActeonConfig,
    gateway: &Arc<Gateway>,
) -> (
    Option<acteon_server::templates_loader::StaticTemplatesHandle>,
    Option<acteon_server::quotas_loader::StaticQuotasHandle>,
) {
    let static_templates = bootstrap_static_templates(config, gateway).await;
    let static_quotas = bootstrap_static_quotas(config, gateway).await;
    (static_templates, static_quotas)
}

async fn bootstrap_static_templates(
    config: &ActeonConfig,
    gateway: &Arc<Gateway>,
) -> Option<acteon_server::templates_loader::StaticTemplatesHandle> {
    if config.templates.directory.is_some() || config.templates.profiles_directory.is_some() {
        warn!(
            "[server.templates].directory / .profiles_directory are deprecated and ignored — use `manifest_file` instead"
        );
    }

    let manifest = config.templates.manifest_file.as_ref()?;
    let path = std::path::PathBuf::from(manifest);
    let nudge = Arc::new(tokio::sync::Notify::new());
    let state_store_for_load = gateway.as_ref().state_store().clone();

    match acteon_server::templates_loader::reload_from_file(&path, gateway, &state_store_for_load)
        .await
    {
        Ok(report) => info!(
            path = %path.display(),
            templates_upserted = report.templates_upserted,
            templates_deleted = report.templates_deleted,
            profiles_upserted = report.profiles_upserted,
            profiles_deleted = report.profiles_deleted,
            skipped = report.skipped,
            "static templates loaded at startup"
        ),
        Err(e) => warn!(
            path = %path.display(),
            error = %e,
            "failed to load static templates at startup (continuing without)"
        ),
    }
    if config.templates.watch {
        let gw = Arc::clone(gateway);
        let store_for_watch = state_store_for_load;
        let path_for_watch = path.clone();
        acteon_server::file_watcher::spawn_watcher(
            path.clone(),
            acteon_server::file_watcher::WatchMode::SingleFile,
            acteon_server::file_watcher::DEFAULT_DEBOUNCE,
            Some(Arc::clone(&nudge)),
            move || {
                let gw = Arc::clone(&gw);
                let store = store_for_watch.clone();
                let path = path_for_watch.clone();
                async move {
                    info!(path = %path.display(), "reloading static templates");
                    match acteon_server::templates_loader::reload_from_file(&path, &gw, &store)
                        .await
                    {
                        Ok(report) => info!(
                            templates_upserted = report.templates_upserted,
                            templates_deleted = report.templates_deleted,
                            profiles_upserted = report.profiles_upserted,
                            profiles_deleted = report.profiles_deleted,
                            skipped = report.skipped,
                            "static templates reloaded"
                        ),
                        Err(e) => warn!(error = %e, "static template reload failed"),
                    }
                }
            },
        );
    }
    Some(acteon_server::templates_loader::StaticTemplatesHandle { path, nudge })
}

async fn bootstrap_static_quotas(
    config: &ActeonConfig,
    gateway: &Arc<Gateway>,
) -> Option<acteon_server::quotas_loader::StaticQuotasHandle> {
    let policies_file = config.quotas.policies_file.as_ref()?;
    let path = std::path::PathBuf::from(policies_file);
    let nudge = Arc::new(tokio::sync::Notify::new());
    let state_store_for_load = gateway.as_ref().state_store().clone();

    match acteon_server::quotas_loader::reload_from_file(&path, gateway, &state_store_for_load)
        .await
    {
        Ok(report) => info!(
            path = %path.display(),
            upserted = report.upserted,
            deleted = report.deleted,
            skipped = report.skipped,
            "static quotas loaded at startup"
        ),
        Err(e) => warn!(
            path = %path.display(),
            error = %e,
            "failed to load static quotas at startup (continuing without)"
        ),
    }
    if config.quotas.watch {
        let watcher = acteon_server::quotas_loader::QuotaWatcher::new(
            path.clone(),
            Arc::clone(gateway),
            state_store_for_load,
            Arc::clone(&nudge),
        );
        watcher.spawn();
    }
    Some(acteon_server::quotas_loader::StaticQuotasHandle { path, nudge })
}

/// Build the inbound TLS server configuration when `[tls].enabled = true`.
pub(crate) fn build_server_tls_config(
    config: &ActeonConfig,
    addr: &str,
) -> Result<Option<Arc<rustls::ServerConfig>>, Box<dyn std::error::Error>> {
    if !config.tls.enabled {
        info!(address = %addr, "acteon-server listening");
        return Ok(None);
    }
    let (cert_path, key_path) = match (
        config.tls.server.cert_path.as_deref(),
        config.tls.server.key_path.as_deref(),
    ) {
        (Some(cert), Some(key)) => (cert, key),
        (Some(_), None) | (None, Some(_)) => {
            return Err(
                "tls.server.cert_path and tls.server.key_path must both be set when tls.enabled = true"
                    .into(),
            );
        }
        (None, None) => {
            return Err(
                "tls.enabled is true but tls.server.cert_path and tls.server.key_path are not configured"
                    .into(),
            );
        }
    };
    let min_version = acteon_crypto::tls::MinTlsVersion::parse(&config.tls.server.min_version)
        .ok_or_else(|| {
            format!(
                "invalid tls.server.min_version: {:?}",
                config.tls.server.min_version
            )
        })?;
    let pq_mode = acteon_crypto::tls::PostQuantumTlsMode::parse(&config.tls.server.post_quantum)
        .ok_or_else(|| {
            format!(
                "invalid tls.server.post_quantum: {:?}",
                config.tls.server.post_quantum
            )
        })?;
    let tls = acteon_crypto::tls::build_server_config_with_pqc(
        cert_path,
        key_path,
        config.tls.server.client_ca_path.as_deref(),
        min_version,
        pq_mode,
    )
    .map_err(|e| format!("TLS server config: {e}"))?;
    info!(
        address = %addr,
        cert = cert_path,
        mtls = config.tls.server.client_ca_path.is_some(),
        post_quantum = pq_mode.as_str(),
        "acteon-server listening (HTTPS)"
    );
    Ok(Some(tls))
}

/// Handles drained in order during graceful shutdown.
pub(crate) struct ShutdownHandles {
    pub background_processor: Option<(tokio::sync::mpsc::Sender<()>, tokio::task::JoinHandle<()>)>,
    pub background_consumers: tokio::task::JoinSet<()>,
    pub agent_service_driver: Option<acteon_server::execution_authority::AgentServiceDriver>,
    #[cfg(feature = "bus")]
    pub bus_reconciler_stop: tokio_util::sync::CancellationToken,
    #[cfg(feature = "bus")]
    pub bus_reconciler_handle: Option<tokio::task::JoinHandle<()>>,
    #[cfg(feature = "bus")]
    pub bus_sessions: Arc<acteon_server::bus_sessions::BusSessionRegistry>,
    pub gateway: Arc<Gateway>,
    pub telemetry_guard: acteon_server::telemetry::TelemetryGuard,
}

/// Serve requests until a shutdown signal arrives (or the listener exits), then
/// drain HTTP/SSE connections, background workers, audit tasks, and telemetry
/// within the shared shutdown deadline.
pub(crate) async fn serve_and_shutdown(
    listener: tokio::net::TcpListener,
    app: axum::Router,
    tls_config: Option<Arc<rustls::ServerConfig>>,
    shutdown_timeout_seconds: u64,
    mut handles: ShutdownHandles,
) -> Result<(), Box<dyn std::error::Error>> {
    let shutdown =
        acteon_server::serving::Shutdown::new(Duration::from_secs(shutdown_timeout_seconds));
    let server = acteon_server::serving::serve(listener, app, tls_config, shutdown.clone());
    tokio::pin!(server);
    let finished = tokio::select! {
        () = shutdown_signal() => None,
        result = &mut server => Some(result),
    };
    shutdown.begin();

    // Signal every producer before awaiting any drain. HTTP/SSE connections and
    // workers all consume the same deadline, including after a listener error.
    if let Some((shutdown_tx, _)) = &handles.background_processor {
        let _ = shutdown_tx.try_send(());
    }
    if let Some(driver) = &handles.agent_service_driver {
        driver.begin_shutdown();
    }
    #[cfg(feature = "bus")]
    {
        handles.bus_reconciler_stop.cancel();
        handles.bus_sessions.begin_shutdown();
    }
    let drain_server = async {
        match finished {
            Some(result) => result,
            None => server.await,
        }
    };
    let drain_background = async {
        if let Some((_, handle)) = handles.background_processor {
            shutdown.join(handle).await;
        }
        shutdown.drain(&mut handles.background_consumers).await;
    };
    let drain_bus = async {
        #[cfg(feature = "bus")]
        {
            if let Some(handle) = handles.bus_reconciler_handle {
                shutdown.join(handle).await;
            }
            if tokio::time::timeout_at(shutdown.deadline(), handles.bus_sessions.shutdown())
                .await
                .is_err()
            {
                warn!("bus sessions exceeded shared shutdown deadline");
            }
        }
    };
    let drain_driver = async {
        if let Some(driver) = handles.agent_service_driver {
            driver.shutdown(shutdown.remaining()).await;
        }
    };
    let (server_result, (), (), ()) =
        tokio::join!(drain_server, drain_background, drain_bus, drain_driver);

    // No new HTTP work can create audit tasks after the transport has drained.
    if tokio::time::timeout_at(shutdown.deadline(), handles.gateway.shutdown())
        .await
        .is_err()
    {
        warn!("audit tasks exceeded shared shutdown deadline");
    }
    handles
        .telemetry_guard
        .shutdown_with_timeout(shutdown.remaining());
    server_result?;

    info!("acteon-server shut down");
    Ok(())
}

/// Wait for SIGINT (Ctrl+C) or SIGTERM to start the shared shutdown budget.
async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install SIGTERM handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => { info!("received SIGINT"); }
        () = terminate => { info!("received SIGTERM"); }
    }
}
