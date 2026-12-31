mod main_auth;
mod main_background;
mod main_gateway;
mod main_providers;
mod main_serving;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use clap::{Parser, Subcommand, ValueEnum};
use tracing::{info, warn};

use acteon_executor::ExecutorConfig;
use acteon_gateway::GatewayBuilder;
use acteon_gateway::group_manager::GroupManager;
use acteon_rules_yaml::YamlFrontend;
use acteon_server::api::AppState;
use acteon_server::auth::AuthProvider;
use acteon_server::auth::crypto::{
    ExposeSecret, MasterKey, decrypt_auth_config, decrypt_value, encrypt_value, parse_master_key,
};
use acteon_server::config::{ActeonConfig, ConfigSnapshot};
use acteon_server::ratelimit::{RateLimitFileConfig, RateLimiter};

/// Acteon gateway HTTP server.
#[derive(Parser, Debug)]
#[command(name = "acteon-server", about = "Standalone HTTP server for Acteon")]
struct Cli {
    /// Path to the TOML configuration file.
    #[arg(short, long, default_value = "acteon.toml")]
    config: String,

    /// Override the bind host.
    #[arg(long)]
    host: Option<String>,

    /// Override the bind port.
    #[arg(long)]
    port: Option<u16>,

    /// Permit an unauthenticated non-loopback listener for development.
    #[arg(long)]
    allow_unauthenticated_remote: bool,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum UpgradePurpose {
    Execution,
    AuthenticationControl,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Encrypt a value for use in auth.toml. Reads plaintext from stdin.
    Encrypt,
    /// Run database migrations for configured state and audit backends, then exit.
    Migrate,
    /// Preview an authority protocol cutover; apply only with its reviewed digest.
    ScopeUpgrade {
        #[arg(long)]
        namespace: String,
        #[arg(long)]
        tenant: String,
        #[arg(long, value_enum)]
        purpose: UpgradePurpose,
        #[arg(long)]
        source_id: Option<String>,
        #[arg(long)]
        actor: String,
        #[arg(long)]
        reason: String,
        #[arg(long)]
        review_digest: Option<String>,
    },
    /// Preview or apply the reviewed backend-wide A2A callback cutover.
    A2aPushCutover {
        #[arg(long)]
        actor: String,
        #[arg(long)]
        reason: String,
        #[arg(long)]
        review_digest: Option<String>,
    },
}

type PreparedAuth = Option<(
    std::path::PathBuf,
    acteon_server::auth::config::AuthFileConfig,
)>;

struct StorageAndSecurity {
    store: Arc<dyn acteon_state::StateStore>,
    lock: Arc<dyn acteon_state::DistributedLock>,
    audit_store: Option<Arc<dyn acteon_audit::store::AuditStore>>,
    master_key: Option<MasterKey>,
    prepared_auth: PreparedAuth,
    rate_limiter: Option<Arc<RateLimiter>>,
    group_manager: Arc<GroupManager>,
    payload_encryptor: Option<Arc<acteon_crypto::PayloadEncryptor>>,
}

struct BuiltGateway {
    gateway: acteon_gateway::Gateway,
    execution_providers: acteon_server::execution_authority::ExecutionProviderRegistry,
    embedding_bridge: Option<Arc<acteon_embedding::EmbeddingBridge>>,
    server_signing_key: Option<Arc<acteon_crypto::signing::ActionSigningKey>>,
    #[cfg(feature = "swarm")]
    swarm_registry_state: Option<Arc<acteon_swarm_provider::SwarmRunRegistry>>,
    #[cfg(feature = "swarm")]
    swarm_reaper_handle: Option<tokio::task::JoinHandle<()>>,
}

struct AppRouterInputs {
    gateway: Arc<acteon_gateway::Gateway>,
    gateway_metrics: Arc<acteon_gateway::GatewayMetrics>,
    audit_store: Option<Arc<dyn acteon_audit::store::AuditStore>>,
    auth_provider: Option<Arc<AuthProvider>>,
    execution_runtime: Option<Arc<acteon_server::execution_authority::ExecutionAuthorityRuntime>>,
    rate_limiter: Option<Arc<RateLimiter>>,
    embedding_bridge: Option<Arc<acteon_embedding::EmbeddingBridge>>,
    master_key: Option<MasterKey>,
    server_signing_key: Option<Arc<acteon_crypto::signing::ActionSigningKey>>,
    shared_http_client: reqwest::Client,
    #[cfg(feature = "swarm")]
    swarm_registry: Option<Arc<acteon_swarm_provider::SwarmRunRegistry>>,
    #[cfg(feature = "bus")]
    bus_backend: Option<Arc<dyn acteon_bus::BusBackend>>,
    #[cfg(feature = "bus")]
    bus_sessions: Arc<acteon_server::bus_sessions::BusSessionRegistry>,
}

fn load_cli_config(cli: &Cli) -> Result<ActeonConfig, Box<dyn std::error::Error>> {
    if matches!(
        &cli.command,
        Some(Commands::ScopeUpgrade { .. } | Commands::A2aPushCutover { .. })
    ) && !Path::new(&cli.config).exists()
    {
        return Err(
            "state migration commands require an existing backend configuration file".into(),
        );
    }

    // Load configuration from TOML file, or use defaults if the file does not exist.
    let config: ActeonConfig = if Path::new(&cli.config).exists() {
        let contents = std::fs::read_to_string(&cli.config)?;
        toml::from_str(&contents)?
    } else {
        toml::from_str("")?
    };
    Ok(config)
}

async fn init_storage_and_security(
    config: &ActeonConfig,
    config_path: &str,
    shared_http_client: &reqwest::Client,
) -> Result<StorageAndSecurity, Box<dyn std::error::Error>> {
    // Create the state backend.
    let (store, lock) = acteon_server::state_factory::create_state(&config.state).await?;
    acteon_server::a2a_push_cutover::verify_a2a_push_cutover_fence(store.as_ref()).await?;

    // Create the audit store if enabled.
    let audit_store = if config.audit.enabled {
        let store = acteon_server::audit_factory::create_audit_store(
            &config.audit,
            Some(shared_http_client),
        )
        .await?;
        info!(backend = %config.audit.backend, "audit store initialized");
        Some(store)
    } else {
        None
    };

    // Parse the master key if available (used by auth and encrypted config values).
    let master_key = std::env::var("ACTEON_AUTH_KEY")
        .ok()
        .map(|raw| parse_master_key(&raw).map_err(|e| format!("invalid ACTEON_AUTH_KEY: {e}")))
        .transpose()?;

    if config.auth.enabled && master_key.is_none() {
        return Err("ACTEON_AUTH_KEY environment variable is required when auth is enabled".into());
    }

    if config.auth.authority.is_some() && !config.auth.enabled {
        return Err("auth authority requires authentication to be enabled".into());
    }

    // Validate credentials before an execution runtime can publish permits.
    let prepared_auth = load_prepared_auth(config, config_path, master_key.as_ref())?;
    let rate_limiter = load_rate_limiter(config, config_path, &store)?;
    let group_manager = Arc::new(GroupManager::new());
    let payload_encryptor = init_payload_encryptor(config)?;
    let audit_store = decorate_audit_store(audit_store, config, payload_encryptor.as_ref());

    Ok(StorageAndSecurity {
        store,
        lock,
        audit_store,
        master_key,
        prepared_auth,
        rate_limiter,
        group_manager,
        payload_encryptor,
    })
}

async fn build_configured_gateway<F>(
    config: &ActeonConfig,
    storage: &StorageAndSecurity,
    exec_config: &ExecutorConfig,
    loaded_outbound_tls: Option<&Arc<acteon_crypto::tls::LoadedTlsClientConfig>>,
    shared_http_client: &reqwest::Client,
    http_builder: &F,
) -> Result<BuiltGateway, Box<dyn std::error::Error>>
where
    F: Fn() -> Result<reqwest::ClientBuilder, acteon_crypto::tls::TlsError>,
{
    let external_url = config
        .server
        .external_url
        .clone()
        .unwrap_or_else(|| format!("http://{}:{}", config.server.host, config.server.port));

    let mut builder = GatewayBuilder::new()
        .state(Arc::clone(&storage.store))
        .lock(Arc::clone(&storage.lock))
        .executor_config(exec_config.clone())
        .dlq_enabled(config.executor.dlq_enabled)
        .group_manager(Arc::clone(&storage.group_manager))
        .external_url(external_url);

    if let Some(seconds) = config.executor.dlq_retention_seconds {
        builder = builder.dlq_retention(Duration::from_secs(seconds));
    }

    let server_signing_key =
        main_gateway::parse_server_signing_key(config, storage.master_key.as_ref())?;

    if let Some(ref enc) = storage.payload_encryptor {
        builder = builder.payload_encryptor(Arc::clone(enc));
    }
    if let Some(ref sk) = server_signing_key {
        builder = builder.server_signing_key(Arc::clone(sk));
    }
    if let Some(ref tz) = config.rules.default_timezone {
        builder = builder.default_timezone(tz);
    }

    let main_gateway::WiredGatewayExtensions {
        mut builder,
        embedding_bridge,
    } = main_gateway::wire_gateway_extensions(
        builder,
        config,
        storage.master_key.as_ref(),
        storage.audit_store.as_ref(),
        http_builder,
    )?;

    // Shared handle to the swarm provider's in-memory registry. All
    // `swarm`-type providers share a single registry so the API layer
    // can expose a unified /v1/swarm/runs surface regardless of how
    // many logical swarm providers are defined.
    #[cfg(feature = "swarm")]
    let mut swarm_registry_state: Option<Arc<acteon_swarm_provider::SwarmRunRegistry>> = None;

    let mut execution_providers =
        acteon_server::execution_authority::ExecutionProviderRegistry::default();

    builder = main_providers::register_configured_providers(
        builder,
        &mut execution_providers,
        config,
        loaded_outbound_tls,
        shared_http_client,
        storage.master_key.as_ref(),
        #[cfg(feature = "swarm")]
        &mut swarm_registry_state,
    )
    .await?;

    // Spawn the swarm-run reaper if a swarm provider is configured so
    // terminal runs don't accumulate unbounded in the registry.
    #[cfg(feature = "swarm")]
    let swarm_reaper_handle = swarm_registry_state.as_ref().map(|reg| {
        // 24h retention, sweep every 5 minutes. Operators who want a
        // different retention can adjust the numbers here; the reaper is
        // a last line of defence, not the canonical retention source.
        reg.spawn_reaper(Duration::from_hours(24), Duration::from_secs(300))
    });

    builder = main_gateway::wire_enrichments(builder, config)
        .max_inline_bytes(config.attachments.max_inline_bytes)
        .max_attachments_per_action(config.attachments.max_attachments_per_action);

    let gateway = builder.build()?;
    Ok(BuiltGateway {
        gateway,
        execution_providers,
        embedding_bridge,
        server_signing_key,
        #[cfg(feature = "swarm")]
        swarm_registry_state,
        #[cfg(feature = "swarm")]
        swarm_reaper_handle,
    })
}

async fn build_app_router(
    config: &ActeonConfig,
    inputs: AppRouterInputs,
) -> Result<(axum::Router, Option<tokio::task::JoinHandle<()>>), Box<dyn std::error::Error>> {
    let connection_registry = Arc::new(acteon_server::api::stream::ConnectionRegistry::new(
        config.server.max_sse_connections_per_tenant.unwrap_or(10),
    ));
    let config_snapshot = ConfigSnapshot::from(config);
    let analytics_store = if let Some(ref audit) = inputs.audit_store {
        acteon_server::analytics_factory::create_analytics_store(audit).await
    } else {
        None
    };
    let dispatch_semaphore = Arc::new(tokio::sync::Semaphore::new(
        config.server.max_concurrent_dispatch,
    ));
    let signature_verifier = main_auth::build_signature_verifier(
        config,
        inputs.master_key.as_ref(),
        inputs.server_signing_key.as_ref(),
    )?;
    let (static_templates, static_quotas) =
        main_serving::bootstrap_static_catalogs(config, &inputs.gateway).await;

    let timeline = acteon_server::timeline_factory::create(
        config,
        inputs.gateway.as_ref().state_store().clone(),
        inputs.shared_http_client,
    )
    .await?;
    let timeline_maintenance = timeline
        .clone()
        .map(acteon_server::timeline_factory::spawn_maintenance);
    #[cfg(feature = "bus")]
    spawn_timeline_bus_consumers(timeline.as_ref(), inputs.bus_backend.as_ref())?;

    let state = AppState {
        timeline,
        gateway: inputs.gateway,
        metrics: inputs.gateway_metrics,
        audit: inputs.audit_store,
        analytics: analytics_store,
        auth: inputs.auth_provider,
        execution_authority: inputs.execution_runtime,
        rate_limiter: inputs.rate_limiter,
        embedding: inputs
            .embedding_bridge
            .as_ref()
            .map(|b| Arc::clone(b) as Arc<dyn acteon_rules::EmbeddingEvalSupport>),
        embedding_metrics: inputs.embedding_bridge.as_ref().map(|b| b.metrics()),
        connection_registry: Some(connection_registry),
        a2a_discovery_cache: Arc::new(
            acteon_server::api::a2a_discovery_cache::DiscoveryCache::new(),
        ),
        dispatch_semaphore,
        config: config_snapshot,
        static_quotas,
        static_templates,
        ui_path: Some(config.ui.dist_path.clone()),
        ui_enabled: config.ui.enabled,
        cors_allowed_origins: config.server.cors_allowed_origins.clone(),
        signature_verifier,
        replay_protection: if config.signing.enabled && config.signing.reject_replay {
            Some((true, config.signing.replay_ttl_seconds))
        } else {
            None
        },
        #[cfg(feature = "swarm")]
        swarm_registry: inputs.swarm_registry,
        #[cfg(feature = "bus")]
        bus_backend: inputs.bus_backend,
        #[cfg(feature = "bus")]
        bus_schema_validator: acteon_bus::SchemaValidator::new(),
        #[cfg(feature = "bus")]
        bus_sessions: inputs.bus_sessions,
    };
    Ok((acteon_server::api::router(state), timeline_maintenance))
}

struct BootstrappedRuntime {
    gateway: Arc<acteon_gateway::Gateway>,
    gateway_metrics: Arc<acteon_gateway::GatewayMetrics>,
    auth_provider: Option<Arc<AuthProvider>>,
    execution_runtime: Option<Arc<acteon_server::execution_authority::ExecutionAuthorityRuntime>>,
    background_processor: Option<main_background::BackgroundHandle>,
    background_consumers: tokio::task::JoinSet<()>,
    _auth_watcher_handle: Option<tokio::task::JoinHandle<()>>,
    _cleanup_handle: Option<tokio::task::JoinHandle<()>>,
    _a2a_push_worker: tokio::task::JoinHandle<()>,
    #[cfg(feature = "swarm")]
    _swarm_reaper_handle: Option<tokio::task::JoinHandle<()>>,
    #[cfg(feature = "swarm")]
    swarm_registry: Option<Arc<acteon_swarm_provider::SwarmRunRegistry>>,
    embedding_bridge: Option<Arc<acteon_embedding::EmbeddingBridge>>,
    server_signing_key: Option<Arc<acteon_crypto::signing::ActionSigningKey>>,
}

struct StartupSecurity {
    secret_resolver: Arc<acteon_secrets::SecretResolver>,
    finality_verifiers: FinalityVerifiers,
}

async fn bootstrap_runtime_and_workers<F>(
    config: &ActeonConfig,
    storage: &mut StorageAndSecurity,
    mut built: BuiltGateway,
    exec_config: &ExecutorConfig,
    loaded_outbound_tls: Option<&Arc<acteon_crypto::tls::LoadedTlsClientConfig>>,
    startup_security: StartupSecurity,
    http_builder: &F,
) -> Result<BootstrappedRuntime, Box<dyn std::error::Error>>
where
    F: Fn() -> Result<reqwest::ClientBuilder, acteon_crypto::tls::TlsError>,
{
    let StartupSecurity {
        secret_resolver,
        finality_verifiers,
    } = startup_security;
    let execution_runtime = install_execution_authority(
        config,
        &built.execution_providers,
        &mut built.gateway,
        storage,
        exec_config,
        loaded_outbound_tls,
        finality_verifiers,
    )
    .await?;

    // Publish authentication only after actual provider construction and gateway
    // validation. A failed runtime definition must not expose new auth tables.
    let (auth_provider, auth_watcher_handle) = main_auth::init_auth_provider(
        config,
        storage.master_key.as_ref(),
        storage.prepared_auth.take(),
        &storage.store,
        execution_runtime.as_ref(),
    )
    .await?;

    if config.executor.dlq_enabled {
        info!("dead-letter queue enabled");
    }

    load_rules_from_dir(config, &mut built.gateway)?;

    // Invalid credentials or scope projections must not mint deployment permits.
    // Publish only after authentication and rule configuration have succeeded.
    if let Some(runtime) = &execution_runtime {
        runtime
            .publish_deployment_permits(auth_provider.as_deref())
            .await?;
    }

    bootstrap_gateway_state(
        config,
        &built.gateway,
        &storage.store,
        &storage.group_manager,
        built.embedding_bridge.as_ref(),
        storage.payload_encryptor.as_deref(),
    )
    .await;

    let effective_audit = built.gateway.audit_store();
    let cleanup_handle = spawn_audit_cleanup_task(config, effective_audit.as_ref());

    // Snapshot the SSE broadcast sender before sharing the runtime.
    let bg_stream_tx = built.gateway.stream_tx().clone();
    let gateway = Arc::new(built.gateway);
    spawn_rules_hot_reload_watcher(config, &gateway);

    // Snapshot the Arc<GatewayMetrics> at startup so hot-path metric
    // increments share the same counters.
    let gateway_metrics = gateway.as_ref().metrics_arc();
    let a2a_push_worker = spawn_a2a_push_worker(&gateway, http_builder, secret_resolver)?;

    let mut background_consumers = tokio::task::JoinSet::new();
    let background_processor = main_background::spawn_background_processor(
        config,
        &gateway,
        &storage.group_manager,
        &storage.store,
        bg_stream_tx,
        storage.payload_encryptor.as_ref(),
        &mut background_consumers,
    )?;

    Ok(BootstrappedRuntime {
        gateway,
        gateway_metrics,
        auth_provider,
        execution_runtime,
        background_processor,
        background_consumers,
        _auth_watcher_handle: auth_watcher_handle,
        _cleanup_handle: cleanup_handle,
        _a2a_push_worker: a2a_push_worker,
        #[cfg(feature = "swarm")]
        _swarm_reaper_handle: built.swarm_reaper_handle,
        #[cfg(feature = "swarm")]
        swarm_registry: built.swarm_registry_state,
        embedding_bridge: built.embedding_bridge,
        server_signing_key: built.server_signing_key,
    })
}

async fn bind_and_serve(
    cli: &Cli,
    config: &ActeonConfig,
    app: axum::Router,
    agent_driver_runtime: Option<
        Arc<acteon_server::execution_authority::ExecutionAuthorityRuntime>,
    >,
    mut handles: main_serving::ShutdownHandles,
) -> Result<(), Box<dyn std::error::Error>> {
    // Resolve the bind address (CLI overrides take precedence).
    let host = cli.host.as_deref().unwrap_or(&config.server.host);
    let port = cli.port.unwrap_or(config.server.port);
    let addr = format!("{host}:{port}");
    let listener = tokio::net::TcpListener::bind(&addr).await?;

    let tls_config = main_serving::build_server_tls_config(config, &addr)?;
    handles.agent_service_driver = agent_driver_runtime
        .as_ref()
        .zip(config.execution_authority.as_ref())
        .map(|(rt, authority)| rt.spawn_agent_driver(&authority.agent_driver))
        .transpose()?
        .flatten();
    main_serving::serve_and_shutdown(
        listener,
        app,
        tls_config,
        config.server.shutdown_timeout_seconds,
        handles,
    )
    .await
}

fn validate_startup_config(
    cli: &Cli,
    config: &ActeonConfig,
) -> Result<StartupSecurity, Box<dyn std::error::Error>> {
    config.server.validate_exposure(
        cli.host.as_deref().unwrap_or(&config.server.host),
        config.auth.enabled,
        cli.allow_unauthenticated_remote,
    )?;

    // Validate the complete host secret allowlist before any workers or
    // execution authorities become reachable. Values are read lazily at the
    // effect boundary so refreshing a value does not rewrite durable state.
    let secret_resolver = config.secret_custody.build_resolver()?;
    validate_execution_authority_prerequisites(config)?;

    // Resolve every external finality trust root before publishing any authority.
    let finality_verifiers = prepare_finality_verifiers(config)?;
    Ok(StartupSecurity {
        secret_resolver,
        finality_verifiers,
    })
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();

    // Handle `encrypt` before loading config (needs only basic tracing).
    if let Some(Commands::Encrypt) = cli.command {
        init_basic_tracing(false);
        return run_encrypt();
    }

    let config = load_cli_config(&cli)?;
    if let Some(command) = cli.command {
        return run_subcommand(command, &config).await;
    }

    let startup_security = validate_startup_config(&cli, &config)?;

    // Initialize tracing subscriber (with optional OpenTelemetry layer).
    // Must happen after config is loaded so we know whether OTel is enabled,
    // but before any tracing calls.
    let telemetry_guard = acteon_server::telemetry::init(&config.telemetry);
    if !Path::new(&cli.config).exists() {
        info!(path = %cli.config, "config file not found, using defaults");
    }

    let exec_config = build_executor_config(&config);
    // Install aws-lc-rs (with X25519MLKEM768 post-quantum hybrid key exchange
    // enabled first by default) as the process-wide rustls CryptoProvider before
    // any TLS client, server, or backend connection is initialized.
    acteon_crypto::tls::install_default_crypto_provider();

    // Build a shared HTTP client with TLS config for all outbound calls.
    let loaded_outbound_tls = load_outbound_tls(&config)?;
    let http_builder = || -> Result<reqwest::ClientBuilder, acteon_crypto::tls::TlsError> {
        match &loaded_outbound_tls {
            Some(loaded) => loaded.client_builder(),
            None => Ok(reqwest::Client::builder().use_rustls_tls()),
        }
    };
    let shared_http_client = http_builder()?
        .timeout(std::time::Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()?;

    let mut storage = init_storage_and_security(&config, &cli.config, &shared_http_client).await?;
    let built = build_configured_gateway(
        &config,
        &storage,
        &exec_config,
        loaded_outbound_tls.as_ref(),
        &shared_http_client,
        &http_builder,
    )
    .await?;
    let runtime = bootstrap_runtime_and_workers(
        &config,
        &mut storage,
        built,
        &exec_config,
        loaded_outbound_tls.as_ref(),
        startup_security,
        &http_builder,
    )
    .await?;

    #[cfg(feature = "bus")]
    let BusSubsystem {
        backend: bus_backend,
        reconciler_stop: bus_reconciler_stop,
        reconciler_handle: bus_reconciler_handle,
        sessions: bus_sessions,
    } = init_bus_subsystem(&config, &runtime.gateway)?;

    let agent_driver_runtime = runtime.execution_runtime.clone();
    let (app, _timeline_maintenance) = build_app_router(
        &config,
        AppRouterInputs {
            gateway: Arc::clone(&runtime.gateway),
            gateway_metrics: runtime.gateway_metrics,
            audit_store: runtime.gateway.audit_store(),
            auth_provider: runtime.auth_provider,
            execution_runtime: runtime.execution_runtime,
            rate_limiter: storage.rate_limiter,
            embedding_bridge: runtime.embedding_bridge,
            master_key: storage.master_key,
            server_signing_key: runtime.server_signing_key,
            shared_http_client,
            #[cfg(feature = "swarm")]
            swarm_registry: runtime.swarm_registry,
            #[cfg(feature = "bus")]
            bus_backend,
            #[cfg(feature = "bus")]
            bus_sessions: Arc::clone(&bus_sessions),
        },
    )
    .await?;

    bind_and_serve(
        &cli,
        &config,
        app,
        agent_driver_runtime,
        main_serving::ShutdownHandles {
            background_processor: runtime.background_processor,
            background_consumers: runtime.background_consumers,
            agent_service_driver: None,
            #[cfg(feature = "bus")]
            bus_reconciler_stop,
            #[cfg(feature = "bus")]
            bus_reconciler_handle,
            #[cfg(feature = "bus")]
            bus_sessions,
            gateway: runtime.gateway,
            telemetry_guard,
        },
    )
    .await
}

/// Decrypt a config value, requiring `ACTEON_AUTH_KEY` if the value is encrypted.
///
/// - `ENC[...]` values are decrypted using the master key (error if key is missing).
/// - Plain values are returned as-is regardless of whether a key is available.
pub(crate) fn require_decrypt(
    value: &str,
    master_key: Option<&MasterKey>,
) -> Result<String, Box<dyn std::error::Error>> {
    if value.trim().starts_with("ENC[") {
        let mk = master_key.ok_or(
            "ACTEON_AUTH_KEY environment variable is required to decrypt ENC[...] config values",
        )?;
        Ok(decrypt_value(value, mk)?.expose_secret().to_string())
    } else {
        Ok(value.to_owned())
    }
}

/// Run the `migrate` subcommand: initialize database schemas for configured backends and exit.
async fn run_migrate(config: &ActeonConfig) -> Result<(), Box<dyn std::error::Error>> {
    info!(backend = %config.state.backend, "running state backend migrations...");
    let (_store, _lock) = acteon_server::state_factory::create_state(&config.state).await?;
    info!(backend = %config.state.backend, "state backend migrations complete");

    if config.audit.enabled {
        info!(backend = %config.audit.backend, "running audit backend migrations...");
        let _audit = acteon_server::audit_factory::create_audit_store(&config.audit, None).await?;
        info!(backend = %config.audit.backend, "audit backend migrations complete");
    } else {
        info!("audit disabled, skipping audit migrations");
    }

    if config.timeline.enabled {
        info!(backend = %config.timeline.backend, "running timeline backend migrations...");
        let _timeline =
            acteon_server::timeline_factory::create_store(config, reqwest::Client::new()).await?;
        info!(backend = %config.timeline.backend, "timeline backend migrations complete");
    } else {
        info!("timeline disabled, skipping timeline migrations");
    }

    info!("all migrations complete");
    Ok(())
}

/// Run the `encrypt` subcommand: read plaintext from stdin, output ENC[...] to stdout.
fn run_encrypt() -> Result<(), Box<dyn std::error::Error>> {
    let master_key_raw = std::env::var("ACTEON_AUTH_KEY")
        .map_err(|_| "ACTEON_AUTH_KEY environment variable is required for the encrypt command")?;
    let master_key =
        parse_master_key(&master_key_raw).map_err(|e| format!("invalid ACTEON_AUTH_KEY: {e}"))?;

    let mut plaintext = String::new();
    std::io::Read::read_to_string(&mut std::io::stdin(), &mut plaintext)?;
    let plaintext = plaintext.trim_end_matches('\n');

    let encrypted = encrypt_value(plaintext, &master_key)?;
    println!("{encrypted}");
    Ok(())
}

fn init_basic_tracing(to_stderr: bool) {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    if to_stderr {
        tracing_subscriber::fmt()
            .with_writer(std::io::stderr)
            .with_env_filter(filter)
            .init();
    } else {
        tracing_subscriber::fmt().with_env_filter(filter).init();
    }
}

async fn run_subcommand(
    command: Commands,
    config: &ActeonConfig,
) -> Result<(), Box<dyn std::error::Error>> {
    match command {
        Commands::Encrypt => {
            init_basic_tracing(false);
            run_encrypt()
        }
        Commands::Migrate => {
            init_basic_tracing(false);
            run_migrate(config).await
        }
        Commands::ScopeUpgrade {
            namespace,
            tenant,
            purpose,
            source_id,
            actor,
            reason,
            review_digest,
        } => {
            init_basic_tracing(true);
            let purpose = match (purpose, source_id) {
                (UpgradePurpose::Execution, None) => acteon_governance::ScopePurpose::Execution,
                (UpgradePurpose::AuthenticationControl, Some(source_id)) => {
                    acteon_governance::ScopePurpose::AuthenticationControl { source_id }
                }
                _ => {
                    return Err(
                        "authentication-control needs --source-id; execution must omit it".into(),
                    );
                }
            };
            let (store, _lock) = acteon_server::state_factory::create_state(&config.state).await?;
            let plan = acteon_governance::AuthorityCoordinator::plan_scope_upgrade(
                store, &namespace, &tenant, purpose, &actor, &reason,
            )
            .await?;
            let status = if let Some(digest) = review_digest {
                if plan.apply(&digest).await? {
                    "applied"
                } else {
                    "reconciled"
                }
            } else {
                "preview"
            };
            println!(
                "{}",
                serde_json::to_string_pretty(
                    &serde_json::json!({"status": status, "plan": plan.report()})
                )?
            );
            Ok(())
        }
        Commands::A2aPushCutover {
            actor,
            reason,
            review_digest,
        } => {
            init_basic_tracing(true);
            let (store, _lock) = acteon_server::state_factory::create_state(&config.state).await?;
            let plan =
                acteon_server::a2a_push_cutover::A2aPushCutoverPlan::preview(store, actor, reason)
                    .await?;
            let status = if let Some(digest) = review_digest {
                if plan.apply(&digest).await? {
                    "applied"
                } else {
                    "already_applied"
                }
            } else {
                "preview"
            };
            println!(
                "{}",
                serde_json::to_string_pretty(
                    &serde_json::json!({"status": status, "plan": plan.report()})
                )?
            );
            Ok(())
        }
    }
}

fn validate_execution_authority_prerequisites(
    config: &ActeonConfig,
) -> Result<(), Box<dyn std::error::Error>> {
    if config.execution_authority.is_some() {
        if !config.auth.enabled || config.auth.authority.is_none() {
            return Err(
                "execution authority requires enabled shared authentication authority".into(),
            );
        }
        if config.llm_guardrail.enabled
            || config.embedding.enabled
            || !config.enrichments.is_empty()
        {
            return Err(
                "execution authority does not yet qualify guardrail, embedding or enrichment calls"
                    .into(),
            );
        }
    }
    Ok(())
}

type FinalityVerifiers = (
    Vec<acteon_server::execution_authority::TrustedReconciliationInstallation>,
    Vec<acteon_server::execution_authority::TrustedFederationFinalityInstallation>,
);

fn prepare_finality_verifiers(
    config: &ActeonConfig,
) -> Result<FinalityVerifiers, Box<dyn std::error::Error>> {
    let read_env = |name: &str| std::env::var(name).ok().map(zeroize::Zeroizing::new);
    acteon_server::config::validate_finality_source_key_separation(
        &config.reconciliation_sources,
        &config.federation_finality_sources,
        read_env,
    )?;
    acteon_server::config::validate_federation_capability_key_separation(
        config.execution_authority.as_ref(),
        &config.reconciliation_sources,
        &config.federation_finality_sources,
        read_env,
    )?;
    let reconciliation = acteon_server::config::prepare_reconciliation_sources(
        &config.reconciliation_sources,
        config.execution_authority.as_ref(),
        read_env,
    )?;
    let federation_finality = acteon_server::config::prepare_federation_finality_sources(
        &config.federation_finality_sources,
        config.execution_authority.as_ref(),
        read_env,
    )?;
    Ok((reconciliation, federation_finality))
}

fn build_executor_config(config: &ActeonConfig) -> ExecutorConfig {
    let mut exec_config = ExecutorConfig::default();
    if let Some(retries) = config.executor.max_retries {
        exec_config.max_retries = retries;
    }
    if let Some(timeout) = config.executor.timeout_seconds {
        exec_config.execution_timeout = Duration::from_secs(timeout);
    }
    if let Some(concurrent) = config.executor.max_concurrent {
        exec_config.max_concurrent = concurrent;
    }
    exec_config
}

fn load_outbound_tls(
    config: &ActeonConfig,
) -> Result<Option<Arc<acteon_crypto::tls::LoadedTlsClientConfig>>, Box<dyn std::error::Error>> {
    if !config.tls.enabled {
        return Ok(None);
    }
    if config.tls.client.danger_accept_invalid_certs {
        warn!(
            "TLS certificate verification is DISABLED (danger_accept_invalid_certs = true). \
             All outbound HTTPS connections will accept any certificate. \
             This setting MUST NOT be used in production."
        );
    }
    let client_min_version = acteon_crypto::tls::MinTlsVersion::parse(
        &config.tls.client.min_version,
    )
    .ok_or_else(|| {
        format!(
            "invalid tls.client.min_version: {:?}",
            config.tls.client.min_version
        )
    })?;
    let client_pq_mode = acteon_crypto::tls::PostQuantumTlsMode::parse(
        &config.tls.client.post_quantum,
    )
    .ok_or_else(|| {
        format!(
            "invalid tls.client.post_quantum: {:?}",
            config.tls.client.post_quantum
        )
    })?;
    Ok(Some(Arc::new(
        acteon_crypto::tls::LoadedTlsClientConfig::load_with_policy(
            config.tls.client.cert_path.as_deref(),
            config.tls.client.key_path.as_deref(),
            config.tls.client.ca_bundle_path.as_deref(),
            config.tls.client.danger_accept_invalid_certs,
            client_min_version,
            client_pq_mode,
        )?,
    )))
}

fn resolve_relative_config_path(config_path: &str, relative_or_abs: &str) -> std::path::PathBuf {
    if Path::new(relative_or_abs).is_relative() {
        Path::new(config_path)
            .parent()
            .unwrap_or(Path::new("."))
            .join(relative_or_abs)
    } else {
        Path::new(relative_or_abs).to_path_buf()
    }
}

fn load_prepared_auth(
    config: &ActeonConfig,
    config_path: &str,
    master_key: Option<&MasterKey>,
) -> Result<
    Option<(
        std::path::PathBuf,
        acteon_server::auth::config::AuthFileConfig,
    )>,
    Box<dyn std::error::Error>,
> {
    if !config.auth.enabled {
        return Ok(None);
    }
    let auth_master_key = master_key.ok_or("authentication master key unavailable")?;
    let auth_path = resolve_relative_config_path(
        config_path,
        config.auth.config_path.as_deref().unwrap_or("auth.toml"),
    );

    let auth_contents = std::fs::read_to_string(&auth_path)
        .map_err(|e| format!("failed to read auth config at {}: {e}", auth_path.display()))?;
    let mut auth_config: acteon_server::auth::config::AuthFileConfig =
        toml::from_str(&auth_contents).map_err(|e| format!("failed to parse auth config: {e}"))?;

    decrypt_auth_config(&mut auth_config, auth_master_key)?;
    AuthProvider::validate_configuration(&auth_config)?;
    if config.auth.authority.is_some() && auth_config.authority_revision.is_none_or(|r| r == 0) {
        return Err("shared authentication requires a positive authority_revision".into());
    }
    Ok(Some((auth_path, auth_config)))
}

fn load_rate_limiter(
    config: &ActeonConfig,
    config_path: &str,
    store: &Arc<dyn acteon_state::StateStore>,
) -> Result<Option<Arc<RateLimiter>>, Box<dyn std::error::Error>> {
    if !config.rate_limit.enabled {
        return Ok(None);
    }
    let rl_path = resolve_relative_config_path(
        config_path,
        config
            .rate_limit
            .config_path
            .as_deref()
            .unwrap_or("ratelimit.toml"),
    );
    let rl_contents = std::fs::read_to_string(&rl_path).map_err(|e| {
        format!(
            "failed to read rate limit config at {}: {e}",
            rl_path.display()
        )
    })?;
    let rl_config: RateLimitFileConfig = toml::from_str(&rl_contents)
        .map_err(|e| format!("failed to parse rate limit config: {e}"))?;
    rl_config.validate()?;

    info!(path = %rl_path.display(), "rate limiter initialized");
    Ok(Some(Arc::new(RateLimiter::new(
        Arc::clone(store),
        rl_config,
        config.rate_limit.on_error,
    ))))
}

/// Parse payload encryption key(s) when `[encryption].enabled = true`.
///
/// Key rotation support:
/// - `ACTEON_PAYLOAD_KEYS="kid:hex,kid:hex,..."` (first key encrypts, all decrypt)
/// - `ACTEON_PAYLOAD_KEY="hex"` (single-key backward compat)
fn init_payload_encryptor(
    config: &ActeonConfig,
) -> Result<Option<Arc<acteon_crypto::PayloadEncryptor>>, Box<dyn std::error::Error>> {
    if !config.encryption.enabled {
        return Ok(None);
    }
    if let Ok(raw_keys) = std::env::var("ACTEON_PAYLOAD_KEYS") {
        let mut entries = Vec::new();
        for pair in raw_keys.split(',') {
            let pair = pair.trim();
            if pair.is_empty() {
                continue;
            }
            let (kid, hex) = pair
                .split_once(':')
                .ok_or_else(|| "invalid ACTEON_PAYLOAD_KEYS entry (expected kid:hex)".to_owned())?;
            let key = acteon_crypto::parse_master_key(hex)
                .map_err(|e| format!("invalid key for kid={kid}: {e}"))?;
            entries.push(acteon_crypto::PayloadKeyEntry {
                kid: kid.to_owned(),
                key,
            });
        }
        if entries.is_empty() {
            return Err("ACTEON_PAYLOAD_KEYS is set but contains no valid key entries".into());
        }
        info!(
            key_count = entries.len(),
            primary_kid = %entries[0].kid,
            "payload encryption at rest enabled (multi-key)"
        );
        Ok(Some(Arc::new(acteon_crypto::PayloadEncryptor::with_keys(
            entries,
        ))))
    } else if let Ok(raw) = std::env::var("ACTEON_PAYLOAD_KEY") {
        let key = acteon_crypto::parse_master_key(&raw)
            .map_err(|e| format!("invalid ACTEON_PAYLOAD_KEY: {e}"))?;
        info!("payload encryption at rest enabled");
        Ok(Some(Arc::new(acteon_crypto::PayloadEncryptor::new(key))))
    } else {
        Err(
            "ACTEON_PAYLOAD_KEY or ACTEON_PAYLOAD_KEYS environment variable is required when encryption.enabled = true"
                .into(),
        )
    }
}

/// Wrap the audit store with encryption (inner) and redaction (outermost,
/// running first on plaintext before encryption).
fn decorate_audit_store(
    audit_store: Option<Arc<dyn acteon_audit::store::AuditStore>>,
    config: &ActeonConfig,
    payload_encryptor: Option<&Arc<acteon_crypto::PayloadEncryptor>>,
) -> Option<Arc<dyn acteon_audit::store::AuditStore>> {
    let store = audit_store?;
    let store = if let Some(enc) = payload_encryptor {
        Arc::new(acteon_audit::EncryptingAuditStore::new(
            store,
            Arc::clone(enc),
        )) as Arc<dyn acteon_audit::store::AuditStore>
    } else {
        store
    };
    if config.audit.redact.enabled && !config.audit.redact.fields.is_empty() {
        let redact_config = acteon_audit::RedactConfig::new(config.audit.redact.fields.clone())
            .with_placeholder(&config.audit.redact.placeholder);
        Some(Arc::new(acteon_audit::RedactingAuditStore::new(
            store,
            &redact_config,
        )) as Arc<dyn acteon_audit::store::AuditStore>)
    } else {
        Some(store)
    }
}

async fn install_execution_authority(
    config: &ActeonConfig,
    execution_providers: &acteon_server::execution_authority::ExecutionProviderRegistry,
    gateway: &mut acteon_gateway::Gateway,
    storage: &StorageAndSecurity,
    exec_config: &ExecutorConfig,
    loaded_outbound_tls: Option<&Arc<acteon_crypto::tls::LoadedTlsClientConfig>>,
    finality_verifiers: FinalityVerifiers,
) -> Result<
    Option<Arc<acteon_server::execution_authority::ExecutionAuthorityRuntime>>,
    Box<dyn std::error::Error>,
> {
    let store = &storage.store;
    let payload_encryptor = storage.payload_encryptor.as_ref();
    let (reconciliation_installations, federation_finality_installations) = finality_verifiers;
    let Some(execution_config) = &config.execution_authority else {
        return Ok(None);
    };
    let control = config.auth.authority.as_ref().unwrap();
    let key = acteon_server::auth::crypto::SecretString::new(
        std::env::var("ACTEON_EXECUTION_AUTHORITY_KEY")
            .map_err(|_| "ACTEON_EXECUTION_AUTHORITY_KEY is required for execution authority")?
            .into(),
    );
    let prepared = execution_providers.prepare(
        execution_config,
        (&control.namespace, &control.tenant),
        key.expose_secret().as_bytes(),
    )?;
    let runtime = acteon_server::execution_authority::ExecutionAuthorityRuntime::install(
        execution_providers,
        prepared,
        acteon_server::execution_authority::ExecutionRuntimeDependencies {
            state: store.clone(),
            executor: exec_config.clone(),
            clock: Arc::new(acteon_time::SystemClock::default()),
            stream_tx: Some(gateway.stream_tx().clone()),
            audit: gateway.audit_store(),
            encryptor: payload_encryptor.cloned(),
            outbound_tls: loaded_outbound_tls.cloned(),
            signing_key: zeroize::Zeroizing::new(key.expose_secret().as_bytes().to_vec()),
        },
    )
    .await?;
    let runtime = if reconciliation_installations.is_empty() {
        runtime
    } else {
        runtime.with_trusted_reconciliation_verifiers(reconciliation_installations)?
    };
    let runtime = Arc::new(if federation_finality_installations.is_empty() {
        runtime
    } else {
        runtime.with_trusted_federation_finality_verifiers(federation_finality_installations)?
    });
    gateway.install_provider_execution_mediator(runtime.mediator());
    gateway.install_chain_execution_mediator(runtime.clone());
    Ok(Some(runtime))
}

fn load_rules_from_dir(
    config: &ActeonConfig,
    gateway: &mut acteon_gateway::Gateway,
) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(ref dir) = config.rules.directory {
        let path = Path::new(dir);
        if path.is_dir() {
            let yaml_frontend = YamlFrontend;
            let frontends: Vec<&dyn acteon_rules::RuleFrontend> = vec![&yaml_frontend];
            let count = gateway.load_rules_from_directory(path, &frontends)?;
            info!(count, directory = %dir, "loaded rules from directory");
        } else {
            tracing::warn!(directory = %dir, "rules directory does not exist");
        }
    }
    Ok(())
}

async fn bootstrap_gateway_state(
    config: &ActeonConfig,
    gateway: &acteon_gateway::Gateway,
    store: &Arc<dyn acteon_state::StateStore>,
    group_manager: &Arc<GroupManager>,
    embedding_bridge: Option<&Arc<acteon_embedding::EmbeddingBridge>>,
    payload_encryptor: Option<&acteon_crypto::PayloadEncryptor>,
) {
    // Templates and profiles publish together through the same revision-fenced
    // loader used after mutations and by background reconciliation.
    match gateway.sync_templates_from_store().await {
        Ok(count) => info!(count, "loaded template catalog from state store"),
        Err(error) => tracing::warn!(%error, "failed to load template catalog from state store"),
    }

    // Load chain definitions from state store on startup.
    match store
        .scan_keys_by_kind(acteon_state::KeyKind::ChainDefinition)
        .await
    {
        Ok(entries) => {
            let mut count = 0usize;
            for (_key, value) in entries {
                if let Ok(chain_cfg) = serde_json::from_str::<acteon_core::ChainConfig>(&value) {
                    let _ = gateway.set_chain_config(chain_cfg);
                    count += 1;
                }
            }
            if count > 0 {
                info!(count, "loaded chain definitions from state store");
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "failed to load chain definitions from state store");
        }
    }

    // Pre-warm the embedding topic cache with topics from loaded rules.
    if let Some(bridge) = embedding_bridge {
        let rules = gateway.rule_snapshot();
        let topics: Vec<&str> = rules
            .rules()
            .iter()
            .flat_map(|r| r.condition.semantic_topics())
            .collect();
        if !topics.is_empty() {
            info!(count = topics.len(), "pre-warming embedding topic cache");
            bridge.warm_topics(&topics).await;
        }
    }

    // Recover pending groups from state store on startup.
    if config.background.enabled
        && !config.background.namespace.is_empty()
        && !config.background.tenant.is_empty()
    {
        match group_manager
            .recover_groups(
                store.as_ref(),
                &config.background.namespace,
                &config.background.tenant,
                payload_encryptor,
            )
            .await
        {
            Ok(count) if count > 0 => {
                info!(count, "recovered pending groups from state store");
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!(error = %e, "failed to recover groups from state store");
            }
        }
    }
}

fn spawn_audit_cleanup_task(
    config: &ActeonConfig,
    audit_store: Option<&Arc<dyn acteon_audit::store::AuditStore>>,
) -> Option<tokio::task::JoinHandle<()>> {
    let audit = audit_store?;
    let interval = Duration::from_secs(config.audit.cleanup_interval_seconds);
    let store = Arc::clone(audit);
    Some(tokio::spawn(async move {
        let mut timer = tokio::time::interval(interval);
        // The first tick completes immediately; skip it so we don't run
        // cleanup at startup.
        timer.tick().await;
        loop {
            timer.tick().await;
            match store.cleanup_expired().await {
                Ok(0) => {}
                Ok(n) => info!(removed = n, "audit cleanup removed expired records"),
                Err(e) => tracing::warn!(error = %e, "audit cleanup failed"),
            }
        }
    }))
}

fn spawn_rules_hot_reload_watcher(config: &ActeonConfig, gateway: &Arc<acteon_gateway::Gateway>) {
    if config.rules.watch
        && let Some(ref dir) = config.rules.directory
    {
        let dir_path = std::path::PathBuf::from(dir);
        if dir_path.is_dir() {
            let gw = Arc::clone(gateway);
            acteon_server::file_watcher::spawn_watcher(
                dir_path.clone(),
                acteon_server::file_watcher::WatchMode::Directory,
                acteon_server::file_watcher::DEFAULT_DEBOUNCE,
                None,
                move || {
                    let gw = Arc::clone(&gw);
                    let dir = dir_path.clone();
                    async move {
                        info!(directory = %dir.display(), "reloading rules from directory");
                        match gw
                            .load_rules_from_directory_async(dir, vec![Arc::new(YamlFrontend)])
                            .await
                        {
                            Ok(count) => info!(count, "rules reloaded"),
                            Err(e) => warn!(error = %e, "rules reload failed"),
                        }
                    }
                },
            );
        }
    }
}

fn spawn_a2a_push_worker<F>(
    gateway: &Arc<acteon_gateway::Gateway>,
    http_builder: &F,
    secret_resolver: Arc<acteon_secrets::SecretResolver>,
) -> Result<tokio::task::JoinHandle<()>, Box<dyn std::error::Error>>
where
    F: Fn() -> Result<reqwest::ClientBuilder, acteon_crypto::tls::TlsError>,
{
    let state_store = gateway.as_ref().state_store().clone();
    let rx = gateway.as_ref().stream_tx().subscribe();
    let worker = acteon_server::api::a2a_push_worker::PushDeliveryWorker::new(
        state_store,
        acteon_http::GuardedClient::from_builder(
            http_builder()?.timeout(Duration::from_secs(30)),
            acteon_http::OutboundPolicy::default(),
            false,
        )?,
        rx,
    )
    .with_secret_resolver(secret_resolver);
    Ok(tokio::spawn(worker.run()))
}

#[cfg(feature = "bus")]
struct BusSubsystem {
    backend: Option<acteon_bus::SharedBackend>,
    reconciler_stop: tokio_util::sync::CancellationToken,
    reconciler_handle: Option<tokio::task::JoinHandle<()>>,
    sessions: Arc<acteon_server::bus_sessions::BusSessionRegistry>,
}

#[cfg(feature = "bus")]
fn init_bus_subsystem(
    config: &ActeonConfig,
    gateway: &Arc<acteon_gateway::Gateway>,
) -> Result<BusSubsystem, Box<dyn std::error::Error>> {
    let bus_backend: Option<acteon_bus::SharedBackend> = if config.bus.enabled {
        let kcfg = acteon_bus::KafkaBusConfig {
            bootstrap_servers: config.bus.kafka.bootstrap_servers.clone(),
            client_id: config.bus.kafka.client_id.clone(),
            produce_timeout_ms: config.bus.kafka.produce_timeout_ms,
            transactional_id: config.bus.kafka.transactional_id.clone(),
            transaction_timeout_ms: config.bus.kafka.transaction_timeout_ms,
            extra: config.bus.kafka.extra.clone(),
        };
        match acteon_bus::KafkaBackend::new(&kcfg) {
            Ok(b) => {
                info!(
                    bootstrap = %kcfg.bootstrap_servers,
                    client_id = %kcfg.client_id,
                    transactional = kcfg.transactional_id.is_some(),
                    transactional_id = ?kcfg.transactional_id,
                    "agentic bus enabled (Kafka backend)"
                );
                Some(b as acteon_bus::SharedBackend)
            }
            Err(e) => {
                tracing::warn!(error = %e, "failed to initialize bus backend; bus endpoints will return 503");
                None
            }
        }
    } else {
        None
    };

    let bus_reconciler_stop = tokio_util::sync::CancellationToken::new();
    let bus_reconciler_handle = if let Some(b) = bus_backend.clone() {
        let store = gateway.as_ref().state_store().clone();
        let cfg = acteon_server::bus_reconciler::BusReconcilerConfig {
            scan_budget: config.background.recovery.budget(),
            ..Default::default()
        };
        cfg.scan_budget.validate()?;
        info!(
            interval_s = cfg.interval.as_secs(),
            min_age_s = cfg.min_age.as_secs(),
            "spawning bus approval reconciler",
        );
        Some(
            acteon_server::bus_reconciler::spawn_bus_approval_reconciler_with_shutdown(
                store,
                b,
                &cfg,
                bus_reconciler_stop.clone(),
            ),
        )
    } else {
        None
    };

    let bus_sessions = Arc::new(acteon_server::bus_sessions::BusSessionRegistry::new(
        config.bus.sessions.clone(),
    )?);

    Ok(BusSubsystem {
        backend: bus_backend,
        reconciler_stop: bus_reconciler_stop,
        reconciler_handle: bus_reconciler_handle,
        sessions: bus_sessions,
    })
}

#[cfg(feature = "bus")]
fn spawn_timeline_bus_consumers(
    timeline: Option<&Arc<acteon_timeline::TimelineService>>,
    bus_backend: Option<&acteon_bus::SharedBackend>,
) -> Result<(), Box<dyn std::error::Error>> {
    let Some(service) = timeline else {
        return Ok(());
    };
    for source in &service.config.sources {
        let backend = bus_backend
            .cloned()
            .ok_or("timeline sources require an enabled bus backend")?;
        let service = Arc::clone(service);
        let source = source.clone();
        tokio::spawn(async move {
            loop {
                match acteon_timeline::bus::consume(Arc::clone(&service), backend.as_ref(), &source)
                    .await
                {
                    Err(
                        error @ (acteon_timeline::Error::Invalid(_)
                        | acteon_timeline::Error::Conflict
                        | acteon_timeline::Error::Json(_)),
                    ) => {
                        tracing::error!(%error, source=%source.source, "timeline source halted on invalid input");
                        break;
                    }
                    Err(error) => tracing::error!(%error, "timeline source restarting"),
                    Ok(()) => (),
                }
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            }
        });
    }
    Ok(())
}
