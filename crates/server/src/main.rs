mod main_background;
mod main_providers;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use clap::{Parser, Subcommand, ValueEnum};
use tracing::{info, warn};

use acteon_core::{
    BranchCondition, BranchOperator, ChainConfig, ChainFailurePolicy, ChainNotificationTarget,
    ChainStepConfig, DispatchStepConfig, StepFailurePolicy,
};
use acteon_executor::ExecutorConfig;
use acteon_gateway::GatewayBuilder;
use acteon_gateway::group_manager::GroupManager;
use acteon_rules_yaml::YamlFrontend;
use acteon_server::api::AppState;
use acteon_server::auth::AuthProvider;
use acteon_server::auth::crypto::{
    ExposeSecret, MasterKey, decrypt_auth_config, decrypt_value, encrypt_value, parse_master_key,
};
use acteon_server::auth::watcher::AuthWatcher;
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

#[tokio::main]
#[allow(clippy::too_many_lines)]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();

    // Handle subcommands (need basic tracing before config is loaded).
    if let Some(Commands::Encrypt) = cli.command {
        tracing_subscriber::fmt()
            .with_env_filter(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
            )
            .init();
        return run_encrypt();
    }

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

    // Handle the `migrate` subcommand before full tracing/OTel init.
    if let Some(Commands::Migrate) = cli.command {
        tracing_subscriber::fmt()
            .with_env_filter(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
            )
            .init();
        return run_migrate(&config).await;
    }

    if let Some(Commands::ScopeUpgrade {
        namespace,
        tenant,
        purpose,
        source_id,
        actor,
        reason,
        review_digest,
    }) = cli.command
    {
        tracing_subscriber::fmt()
            .with_writer(std::io::stderr)
            .with_env_filter(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
            )
            .init();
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
        return Ok(());
    }

    if let Some(Commands::A2aPushCutover {
        actor,
        reason,
        review_digest,
    }) = cli.command
    {
        tracing_subscriber::fmt()
            .with_writer(std::io::stderr)
            .with_env_filter(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
            )
            .init();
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
        return Ok(());
    }

    config.server.validate_exposure(
        cli.host.as_deref().unwrap_or(&config.server.host),
        config.auth.enabled,
        cli.allow_unauthenticated_remote,
    )?;

    // Validate the complete host secret allowlist before any workers or
    // execution authorities become reachable. Values are read lazily at the
    // effect boundary so refreshing a value does not rewrite durable state.
    let secret_resolver = config.secret_custody.build_resolver()?;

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

    // Resolve every external finality trust root before publishing any authority.
    acteon_server::config::validate_finality_source_key_separation(
        &config.reconciliation_sources,
        &config.federation_finality_sources,
        |name| std::env::var(name).ok().map(zeroize::Zeroizing::new),
    )?;
    acteon_server::config::validate_federation_capability_key_separation(
        config.execution_authority.as_ref(),
        &config.reconciliation_sources,
        &config.federation_finality_sources,
        |name| std::env::var(name).ok().map(zeroize::Zeroizing::new),
    )?;
    let reconciliation_installations = acteon_server::config::prepare_reconciliation_sources(
        &config.reconciliation_sources,
        config.execution_authority.as_ref(),
        |name| std::env::var(name).ok().map(zeroize::Zeroizing::new),
    )?;
    let federation_finality_installations =
        acteon_server::config::prepare_federation_finality_sources(
            &config.federation_finality_sources,
            config.execution_authority.as_ref(),
            |name| std::env::var(name).ok().map(zeroize::Zeroizing::new),
        )?;

    // Initialize tracing subscriber (with optional OpenTelemetry layer).
    // Must happen after config is loaded so we know whether OTel is enabled,
    // but before any tracing calls.
    let telemetry_guard = acteon_server::telemetry::init(&config.telemetry);

    if !Path::new(&cli.config).exists() {
        info!(
            path = %cli.config,
            "config file not found, using defaults"
        );
    }

    // Build the executor config from TOML values.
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

    // Install aws-lc-rs (with X25519MLKEM768 post-quantum hybrid key exchange
    // enabled first by default) as the process-wide rustls CryptoProvider before
    // any TLS client, server, or backend connection is initialized.
    acteon_crypto::tls::install_default_crypto_provider();

    // Build a shared HTTP client with TLS config for all outbound calls.
    let loaded_outbound_tls = if config.tls.enabled {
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
        let client_pq_mode =
            acteon_crypto::tls::PostQuantumTlsMode::parse(&config.tls.client.post_quantum)
                .ok_or_else(|| {
                    format!(
                        "invalid tls.client.post_quantum: {:?}",
                        config.tls.client.post_quantum
                    )
                })?;
        Some(std::sync::Arc::new(
            acteon_crypto::tls::LoadedTlsClientConfig::load_with_policy(
                config.tls.client.cert_path.as_deref(),
                config.tls.client.key_path.as_deref(),
                config.tls.client.ca_bundle_path.as_deref(),
                config.tls.client.danger_accept_invalid_certs,
                client_min_version,
                client_pq_mode,
            )?,
        ))
    } else {
        None
    };
    let http_builder = || -> Result<reqwest::ClientBuilder, acteon_crypto::tls::TlsError> {
        match &loaded_outbound_tls {
            Some(loaded) => loaded.client_builder(),
            None => Ok(reqwest::Client::builder().use_rustls_tls()),
        }
    };
    let shared_http_client = http_builder()?.build()?;

    // Create the state backend.
    let (store, lock) = acteon_server::state_factory::create_state(&config.state).await?;
    acteon_server::a2a_push_cutover::verify_a2a_push_cutover_fence(store.as_ref()).await?;

    // Create the audit store if enabled.
    let audit_store = if config.audit.enabled {
        let store = acteon_server::audit_factory::create_audit_store(
            &config.audit,
            Some(&shared_http_client),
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
    let prepared_auth = if config.auth.enabled {
        let auth_master_key = master_key
            .as_ref()
            .ok_or("authentication master key unavailable")?;
        let auth_path = config.auth.config_path.as_deref().unwrap_or("auth.toml");

        // Resolve relative to the config file's directory.
        let auth_path = if Path::new(auth_path).is_relative() {
            Path::new(&cli.config)
                .parent()
                .unwrap_or(Path::new("."))
                .join(auth_path)
        } else {
            Path::new(auth_path).to_path_buf()
        };

        let auth_contents = std::fs::read_to_string(&auth_path)
            .map_err(|e| format!("failed to read auth config at {}: {e}", auth_path.display()))?;
        let mut auth_config: acteon_server::auth::config::AuthFileConfig =
            toml::from_str(&auth_contents)
                .map_err(|e| format!("failed to parse auth config: {e}"))?;

        decrypt_auth_config(&mut auth_config, auth_master_key)?;

        AuthProvider::validate_configuration(&auth_config)?;
        if config.auth.authority.is_some() && auth_config.authority_revision.is_none_or(|r| r == 0)
        {
            return Err("shared authentication requires a positive authority_revision".into());
        }
        Some((auth_path, auth_config))
    } else {
        None
    };

    // Build the rate limiter if enabled.
    let rate_limiter = if config.rate_limit.enabled {
        let rl_path = config
            .rate_limit
            .config_path
            .as_deref()
            .unwrap_or("ratelimit.toml");

        // Resolve relative to the config file's directory.
        let rl_path = if Path::new(rl_path).is_relative() {
            Path::new(&cli.config)
                .parent()
                .unwrap_or(Path::new("."))
                .join(rl_path)
        } else {
            Path::new(rl_path).to_path_buf()
        };

        let rl_contents = std::fs::read_to_string(&rl_path).map_err(|e| {
            format!(
                "failed to read rate limit config at {}: {e}",
                rl_path.display()
            )
        })?;
        let rl_config: RateLimitFileConfig = toml::from_str(&rl_contents)
            .map_err(|e| format!("failed to parse rate limit config: {e}"))?;

        info!(path = %rl_path.display(), "rate limiter initialized");
        Some(Arc::new(RateLimiter::new(
            Arc::clone(&store),
            rl_config,
            config.rate_limit.on_error,
        )))
    } else {
        None
    };

    // Create a shared group manager for the gateway and background processor.
    let group_manager = Arc::new(GroupManager::new());

    // Parse the payload encryption key(s) if available.
    //
    // Key rotation support:
    //   ACTEON_PAYLOAD_KEYS="kid:hex,kid:hex,..."  (first key encrypts, all decrypt)
    //   ACTEON_PAYLOAD_KEY="hex"                    (single-key backward compat)
    let payload_encryptor: Option<Arc<acteon_crypto::PayloadEncryptor>> = if config
        .encryption
        .enabled
    {
        if let Ok(raw_keys) = std::env::var("ACTEON_PAYLOAD_KEYS") {
            let mut entries = Vec::new();
            for pair in raw_keys.split(',') {
                let pair = pair.trim();
                if pair.is_empty() {
                    continue;
                }
                let (kid, hex) = pair.split_once(':').ok_or_else(|| {
                    format!("invalid ACTEON_PAYLOAD_KEYS entry (expected kid:hex): {pair}")
                })?;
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
            Some(Arc::new(acteon_crypto::PayloadEncryptor::with_keys(
                entries,
            )))
        } else if let Ok(raw) = std::env::var("ACTEON_PAYLOAD_KEY") {
            let key = acteon_crypto::parse_master_key(&raw)
                .map_err(|e| format!("invalid ACTEON_PAYLOAD_KEY: {e}"))?;
            let enc = Arc::new(acteon_crypto::PayloadEncryptor::new(key));
            info!("payload encryption at rest enabled");
            Some(enc)
        } else {
            return Err(
                    "ACTEON_PAYLOAD_KEY or ACTEON_PAYLOAD_KEYS environment variable is required when encryption.enabled = true".into(),
                );
        }
    } else {
        None
    };

    // Wrap audit store with encryption if enabled.
    // Wrapping order: EncryptingAuditStore(RedactingAuditStore(Inner))
    // Redaction runs first (on plaintext), then encryption.
    let audit_store: Option<Arc<dyn acteon_audit::store::AuditStore>> = if let Some(store) =
        audit_store
    {
        // Wrap with redaction if configured.
        let store = if config.audit.redact.enabled {
            let redact_config = acteon_audit::RedactConfig::new(config.audit.redact.fields.clone())
                .with_placeholder(&config.audit.redact.placeholder);
            Arc::new(acteon_audit::RedactingAuditStore::new(
                store,
                &redact_config,
            )) as Arc<dyn acteon_audit::store::AuditStore>
        } else {
            store
        };

        // Wrap with encryption if enabled.
        if let Some(ref enc) = payload_encryptor {
            Some(Arc::new(acteon_audit::EncryptingAuditStore::new(
                store,
                Arc::clone(enc),
            )) as Arc<dyn acteon_audit::store::AuditStore>)
        } else {
            Some(store)
        }
    } else {
        None
    };

    // Build the gateway.
    let external_url = config
        .server
        .external_url
        .clone()
        .unwrap_or_else(|| format!("http://{}:{}", config.server.host, config.server.port));

    let mut builder = GatewayBuilder::new()
        .state(Arc::clone(&store))
        .lock(Arc::clone(&lock))
        .executor_config(exec_config.clone())
        .dlq_enabled(config.executor.dlq_enabled)
        .group_manager(Arc::clone(&group_manager))
        .external_url(external_url);

    if let Some(seconds) = config.executor.dlq_retention_seconds {
        builder = builder.dlq_retention(Duration::from_secs(seconds));
    }

    let server_signing_key = if config.signing.enabled {
        if let Some(ref server_key_raw) = config.signing.server_key {
            let decrypted = require_decrypt(server_key_raw, master_key.as_ref())?;
            let server_signer_id = config
                .signing
                .server_signer_id
                .as_deref()
                .unwrap_or("acteon-server");
            let sk = if let Some(ref alg_str) = config.signing.server_key_algorithm {
                let alg = acteon_crypto::signing::SigningAlgorithm::parse(alg_str)?;
                acteon_crypto::signing::parse_signing_key_with_algorithm(
                    &decrypted,
                    alg,
                    server_signer_id,
                )?
            } else {
                acteon_crypto::signing::parse_signing_key(&decrypted, server_signer_id)?
            };
            Some(Arc::new(sk))
        } else {
            None
        }
    } else {
        None
    };

    if let Some(ref enc) = payload_encryptor {
        builder = builder.payload_encryptor(Arc::clone(enc));
    }

    if let Some(ref sk) = server_signing_key {
        builder = builder.server_signing_key(Arc::clone(sk));
    }

    if let Some(ref tz) = config.rules.default_timezone {
        builder = builder.default_timezone(tz);
    }

    if let Some(ref key_configs) = config.server.approval_keys {
        let keys: Vec<acteon_gateway::ApprovalKey> = key_configs
            .iter()
            .map(|kc| {
                let secret = hex::decode(&kc.secret)
                    .map_err(|e| format!("invalid hex in approval_keys id={}: {e}", kc.id))?;
                Ok(acteon_gateway::ApprovalKey {
                    kid: kc.id.clone(),
                    secret,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let keyset = acteon_gateway::ApprovalKeySet::new(keys);
        builder = builder.approval_keys(keyset);
    } else if let Some(ref secret_hex) = config.server.approval_secret {
        let secret =
            hex::decode(secret_hex).map_err(|e| format!("invalid approval_secret hex: {e}"))?;
        builder = builder.approval_secret(secret);
    }

    // Wire LLM guardrail if enabled.
    if config.llm_guardrail.enabled {
        let api_key = require_decrypt(&config.llm_guardrail.api_key, master_key.as_ref())?;

        let mut llm_config = acteon_llm::LlmGuardrailConfig::new(
            &config.llm_guardrail.endpoint,
            &config.llm_guardrail.model,
            api_key,
        );
        if let Some(timeout) = config.llm_guardrail.timeout_seconds {
            llm_config = llm_config.with_timeout(timeout);
        }
        if let Some(temp) = config.llm_guardrail.temperature {
            llm_config = llm_config.with_temperature(temp);
        }
        if let Some(max) = config.llm_guardrail.max_tokens {
            llm_config = llm_config.with_max_tokens(max);
        }
        let llm_client = http_builder()?
            .timeout(Duration::from_secs(llm_config.timeout_seconds))
            .build()
            .map_err(|e| format!("failed to create LLM HTTP client: {e}"))?;
        let evaluator = acteon_llm::HttpLlmEvaluator::with_client(llm_config, llm_client);
        builder = builder
            .llm_evaluator(Arc::new(evaluator))
            .llm_policy(&config.llm_guardrail.policy)
            .llm_policies(config.llm_guardrail.policies.clone())
            .llm_fail_open(config.llm_guardrail.fail_open);
        info!(
            model = %config.llm_guardrail.model,
            fail_open = config.llm_guardrail.fail_open,
            "LLM guardrail enabled"
        );
    }

    // Wire embedding provider for semantic routing if enabled.
    let embedding_bridge: Option<Arc<acteon_embedding::EmbeddingBridge>> =
        if config.embedding.enabled {
            let api_key = require_decrypt(&config.embedding.api_key, master_key.as_ref())?;

            let embedding_config = acteon_embedding::EmbeddingConfig {
                endpoint: config.embedding.endpoint.clone(),
                model: config.embedding.model.clone(),
                api_key,
                timeout_seconds: config.embedding.timeout_seconds,
            };
            let embedding_client = http_builder()?
                .timeout(Duration::from_secs(embedding_config.timeout_seconds))
                .build()
                .map_err(|e| format!("failed to create embedding HTTP client: {e}"))?;
            let provider = acteon_embedding::HttpEmbeddingProvider::with_client(
                embedding_config,
                embedding_client,
            );
            let bridge_config = acteon_embedding::EmbeddingBridgeConfig {
                topic_cache_capacity: config.embedding.topic_cache_capacity,
                topic_cache_ttl_seconds: config.embedding.topic_cache_ttl_seconds,
                text_cache_capacity: config.embedding.text_cache_capacity,
                text_cache_ttl_seconds: config.embedding.text_cache_ttl_seconds,
                fail_open: config.embedding.fail_open,
            };
            let bridge = Arc::new(acteon_embedding::EmbeddingBridge::new(
                Arc::new(provider),
                bridge_config,
            ));
            builder = builder.embedding_support(
                Arc::clone(&bridge) as Arc<dyn acteon_rules::EmbeddingEvalSupport>
            );
            info!(
                model = %config.embedding.model,
                fail_open = config.embedding.fail_open,
                "embedding provider enabled for semantic routing"
            );
            Some(bridge)
        } else {
            None
        };

    // Wire WASM plugin runtime if enabled.
    if config.wasm.enabled {
        let wasm_runtime_config = acteon_wasm_runtime::config::WasmRuntimeConfig {
            enabled: true,
            plugin_dir: config.wasm.plugin_dir.clone(),
            default_memory_limit_bytes: config.wasm.default_memory_limit_bytes,
            default_timeout_ms: config.wasm.default_timeout_ms,
        };
        let registry = acteon_wasm_runtime::WasmPluginRegistry::new(wasm_runtime_config)
            .map_err(|e| format!("failed to create WASM runtime: {e}"))?;

        // Load plugins from the configured directory.
        let loaded = registry
            .load_plugin_dir()
            .map_err(|e| format!("failed to load WASM plugins: {e}"))?;

        let shared = acteon_wasm_runtime::SharedWasmRegistry::new(registry);
        builder = builder.wasm_runtime(Arc::new(shared));
        info!(
            count = loaded,
            dir = config.wasm.plugin_dir.as_deref().unwrap_or("(none)"),
            "WASM plugin runtime enabled"
        );
    }

    // Wire compliance configuration.
    if config.compliance.is_active() {
        let compliance = config.compliance.to_compliance_config();

        // Validate backend compatibility: hash chaining requires a backend
        // that supports atomic sequence number uniqueness for optimistic
        // concurrency in multi-replica deployments. Postgres (UNIQUE
        // constraint), DynamoDB (conditional writes), and memory (dev/test)
        // are supported; ClickHouse and Elasticsearch lack synchronous
        // unique constraints.
        if compliance.hash_chain {
            let backend = config.audit.backend.as_str();
            match backend {
                "postgres" | "memory" | "dynamodb" => {}
                other => {
                    return Err(format!(
                        "compliance hash_chain requires the 'postgres' or 'dynamodb' \
                         audit backend for multi-replica correctness, but the \
                         configured backend is '{other}'. ClickHouse and Elasticsearch \
                         do not support synchronous unique constraints needed for \
                         hash chain integrity. Either switch to 'postgres'/'dynamodb' \
                         or disable hash_chain in [compliance]."
                    )
                    .into());
                }
            }
        }

        info!(
            mode = %compliance.mode,
            sync_audit_writes = compliance.sync_audit_writes,
            immutable_audit = compliance.immutable_audit,
            hash_chain = compliance.hash_chain,
            "compliance mode enabled"
        );
        builder = builder.compliance_config(compliance);
    }

    // Wire task chain definitions.
    for chain_toml in &config.chains.definitions {
        let on_failure = match chain_toml.on_failure.as_deref() {
            Some("abort_no_dlq") => ChainFailurePolicy::AbortNoDlq,
            _ => ChainFailurePolicy::Abort,
        };
        let mut chain_config = ChainConfig::new(&chain_toml.name).with_on_failure(on_failure);
        if let Some(timeout) = chain_toml.timeout_seconds {
            chain_config = chain_config.with_timeout(timeout);
        }
        if let Some(ref on_cancel) = chain_toml.on_cancel {
            chain_config = chain_config.with_on_cancel(ChainNotificationTarget {
                provider: on_cancel.provider.clone(),
                action_type: on_cancel.action_type.clone(),
            });
        }
        for step_toml in &chain_toml.steps {
            if step_toml.dispatch.is_some() {
                let mut conflicts = Vec::new();
                if step_toml.provider.is_some() {
                    conflicts.push("provider");
                }
                if step_toml.action_type.is_some() {
                    conflicts.push("action_type");
                }
                if step_toml.sub_chain.is_some() {
                    conflicts.push("sub_chain");
                }
                if step_toml.parallel.is_some() {
                    conflicts.push("parallel");
                }
                if !conflicts.is_empty() {
                    return Err(format!(
                        "chain '{}' step '{}' sets dispatch with {}; step kinds are mutually exclusive",
                        chain_toml.name,
                        step_toml.name,
                        conflicts.join(", ")
                    )
                    .into());
                }
            }
            let mut step = if let Some(ref dispatch) = step_toml.dispatch {
                ChainStepConfig::new_dispatch(
                    &step_toml.name,
                    DispatchStepConfig {
                        provider: dispatch.provider.clone(),
                        action_type: dispatch.action_type.clone(),
                        dedup_key: dispatch.dedup_key.clone(),
                        inherit_metadata: dispatch.inherit_metadata,
                    },
                    step_toml.payload_template.clone(),
                )
            } else if let Some(ref sub_chain_name) = step_toml.sub_chain {
                ChainStepConfig::new_sub_chain(&step_toml.name, sub_chain_name)
            } else {
                ChainStepConfig::new(
                    &step_toml.name,
                    step_toml.provider.as_deref().unwrap_or(""),
                    step_toml.action_type.as_deref().unwrap_or(""),
                    step_toml.payload_template.clone(),
                )
            };
            if let Some(ref policy) = step_toml.on_failure {
                let step_policy = match policy.as_str() {
                    "skip" => StepFailurePolicy::Skip,
                    "dlq" => StepFailurePolicy::Dlq,
                    _ => StepFailurePolicy::Abort,
                };
                step = step.with_on_failure(step_policy);
            }
            if let Some(delay) = step_toml.delay_seconds {
                step = step.with_delay(delay);
            }
            if let Some(ref retry_toml) = step_toml.retry {
                use acteon_core::chain::{RetryBackoffStrategy, RetryPolicy};
                let strategy = match retry_toml.strategy.as_deref() {
                    Some("linear") => RetryBackoffStrategy::Linear,
                    Some("exponential") => RetryBackoffStrategy::Exponential,
                    _ => RetryBackoffStrategy::Fixed,
                };
                step = step.with_retry(RetryPolicy {
                    max_retries: retry_toml.max_retries,
                    backoff_ms: retry_toml.backoff_ms.unwrap_or(1000),
                    strategy,
                    jitter_ms: retry_toml.jitter_ms,
                });
            }
            for branch_toml in &step_toml.branches {
                let operator = match branch_toml.operator.as_str() {
                    "neq" => BranchOperator::Neq,
                    "contains" => BranchOperator::Contains,
                    "exists" => BranchOperator::Exists,
                    "gt" => BranchOperator::Gt,
                    "lt" => BranchOperator::Lt,
                    "gte" => BranchOperator::Gte,
                    "lte" => BranchOperator::Lte,
                    _ => BranchOperator::Eq,
                };
                step = step.with_branch(BranchCondition::new(
                    &branch_toml.field,
                    operator,
                    branch_toml.value.clone(),
                    &branch_toml.target,
                ));
            }
            if let Some(ref default_next) = step_toml.default_next {
                step = step.with_default_next(default_next);
            }
            chain_config = chain_config.with_step(step);
        }
        builder = builder.chain(chain_config);
    }
    if !config.chains.definitions.is_empty() {
        builder = builder.completed_chain_ttl(Duration::from_secs(
            config.chains.completed_chain_ttl_seconds,
        ));
        info!(
            count = config.chains.definitions.len(),
            "task chains registered"
        );
    }

    if let Some(ref audit) = audit_store {
        builder = builder
            .audit(Arc::clone(audit))
            .audit_store_payload(config.audit.store_payload);
        if let Some(ttl) = config.audit.ttl_seconds {
            builder = builder.audit_ttl_seconds(ttl);
        }
    }

    // Wire circuit breakers if enabled.
    if config.circuit_breaker.enabled {
        let default_cb = acteon_gateway::CircuitBreakerConfig {
            failure_threshold: config.circuit_breaker.failure_threshold,
            success_threshold: config.circuit_breaker.success_threshold,
            recovery_timeout: Duration::from_secs(config.circuit_breaker.recovery_timeout_seconds),
            fallback_provider: None,
        };
        builder = builder.circuit_breaker(default_cb);

        for (provider, override_cfg) in &config.circuit_breaker.providers {
            let provider_cb = acteon_gateway::CircuitBreakerConfig {
                failure_threshold: override_cfg
                    .failure_threshold
                    .unwrap_or(config.circuit_breaker.failure_threshold),
                success_threshold: override_cfg
                    .success_threshold
                    .unwrap_or(config.circuit_breaker.success_threshold),
                recovery_timeout: Duration::from_secs(
                    override_cfg
                        .recovery_timeout_seconds
                        .unwrap_or(config.circuit_breaker.recovery_timeout_seconds),
                ),
                fallback_provider: override_cfg.fallback_provider.clone(),
            };
            builder = builder.circuit_breaker_provider(provider, provider_cb);
        }

        info!(
            failure_threshold = config.circuit_breaker.failure_threshold,
            recovery_timeout_seconds = config.circuit_breaker.recovery_timeout_seconds,
            overrides = config.circuit_breaker.providers.len(),
            "circuit breakers enabled"
        );
    }

    // Shared handle to the swarm provider's in-memory registry. All
    // `swarm`-type providers share a single registry so the API layer
    // can expose a unified /v1/swarm/runs surface regardless of how
    // many logical swarm providers are defined.
    #[cfg(feature = "swarm")]
    let mut swarm_registry_state: Option<
        std::sync::Arc<acteon_swarm_provider::SwarmRunRegistry>,
    > = None;

    let mut execution_providers =
        acteon_server::execution_authority::ExecutionProviderRegistry::default();

    builder = main_providers::register_configured_providers(
        builder,
        &mut execution_providers,
        &config,
        loaded_outbound_tls.as_ref(),
        &shared_http_client,
        master_key.as_ref(),
        #[cfg(feature = "swarm")]
        &mut swarm_registry_state,
    )
    .await?;

    // Spawn the swarm-run reaper if a swarm provider is configured so
    // terminal runs don't accumulate unbounded in the registry.
    #[cfg(feature = "swarm")]
    let _swarm_reaper_handle = swarm_registry_state.as_ref().map(|reg| {
        // 24h retention, sweep every 5 minutes. Operators who want a
        // different retention can adjust the numbers here; the reaper is
        // a last line of defence, not the canonical retention source.
        reg.spawn_reaper(
            std::time::Duration::from_secs(24 * 60 * 60),
            std::time::Duration::from_secs(300),
        )
    });

    // Wire enrichment configs.
    for enrichment_toml in &config.enrichments {
        let enrichment_config = acteon_core::EnrichmentConfig {
            name: enrichment_toml.name.clone(),
            namespace: enrichment_toml.namespace.clone(),
            tenant: enrichment_toml.tenant.clone(),
            action_type: enrichment_toml.action_type.clone(),
            provider: enrichment_toml.provider.clone(),
            lookup_provider: enrichment_toml.lookup_provider.clone(),
            resource_type: enrichment_toml.resource_type.clone(),
            params: enrichment_toml.params.clone(),
            merge_key: enrichment_toml.merge_key.clone(),
            timeout_seconds: enrichment_toml.timeout_seconds,
            failure_policy: enrichment_toml.failure_policy,
        };
        builder = builder.enrichment(enrichment_config);
    }
    if !config.enrichments.is_empty() {
        info!(
            count = config.enrichments.len(),
            "pre-dispatch enrichments configured"
        );
    }

    builder = builder
        .max_inline_bytes(config.attachments.max_inline_bytes)
        .max_attachments_per_action(config.attachments.max_attachments_per_action);

    let mut gateway = builder.build()?;
    let execution_runtime = if let Some(execution_config) = &config.execution_authority {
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
            &execution_providers,
            prepared,
            acteon_server::execution_authority::ExecutionRuntimeDependencies {
                state: store.clone(),
                executor: exec_config.clone(),
                clock: Arc::new(acteon_time::SystemClock::default()),
                stream_tx: Some(gateway.stream_tx().clone()),
                audit: gateway.audit_store(),
                encryptor: payload_encryptor.clone(),
                outbound_tls: loaded_outbound_tls.clone(),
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
        Some(runtime)
    } else {
        None
    };

    // Publish authentication only after actual provider construction and gateway
    // validation. A failed runtime definition must not expose new auth tables.
    let (auth_provider, _auth_watcher_handle) = if config.auth.enabled {
        let auth_master_key = master_key
            .as_ref()
            .ok_or("ACTEON_AUTH_KEY environment variable is required when auth is enabled")?
            .clone();

        let (auth_path, auth_config) =
            prepared_auth.ok_or("authentication configuration was not prepared")?;

        let provider = if let Some(authority_config) = &config.auth.authority {
            let fingerprint_key = acteon_server::auth::crypto::SecretString::new(
                std::env::var("ACTEON_AUTH_AUTHORITY_KEY")
                    .map_err(|_| "ACTEON_AUTH_AUTHORITY_KEY is required for shared auth authority")?
                    .into(),
            );
            let coordinator = if authority_config.bootstrap {
                acteon_governance::AuthorityCoordinator::initialize(
                    Arc::clone(&store),
                    &authority_config.namespace,
                    &authority_config.tenant,
                    acteon_governance::CoordinatorLimits::default(),
                )
                .await?
            } else {
                acteon_governance::AuthorityCoordinator::connect(
                    Arc::clone(&store),
                    &authority_config.namespace,
                    &authority_config.tenant,
                )
                .await?
            };
            let authority = Arc::new(acteon_server::auth::authority::AuthAuthority::new(
                coordinator,
                authority_config,
                fingerprint_key,
            )?);
            if let Some(runtime) = &execution_runtime {
                Arc::new(
                    AuthProvider::new_with_scope_projection(
                        &auth_config,
                        store.clone(),
                        authority,
                        runtime.projectors(),
                    )
                    .await?,
                )
            } else {
                Arc::new(
                    AuthProvider::new_with_authority(&auth_config, Arc::clone(&store), authority)
                        .await?,
                )
            }
        } else {
            Arc::new(AuthProvider::new(&auth_config, Arc::clone(&store))?)
        };
        info!("auth provider initialized");

        // Spawn the auth watcher for hot-reload.
        let watcher_handle = if config.auth.watch.unwrap_or(true) {
            let watcher =
                AuthWatcher::new(Arc::clone(&provider), auth_path.clone(), auth_master_key);
            Some(watcher.spawn())
        } else {
            None
        };

        (Some(provider), watcher_handle)
    } else {
        (None, None)
    };

    if config.executor.dlq_enabled {
        info!("dead-letter queue enabled");
    }

    // Optionally load rules from a directory.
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

    // Invalid credentials or scope projections must not mint deployment permits.
    // Publish only after authentication and rule configuration have succeeded.
    if let Some(runtime) = &execution_runtime {
        runtime
            .publish_deployment_permits(auth_provider.as_deref())
            .await?;
    }

    // Quotas warm lazily through validated, revision-fenced scope reads. A
    // global canonical scan could bypass a blocked discovery bucket and would
    // expose partial configuration while warming individual records.

    // Audit retention reads current durable scope authority. Copying startup
    // records into embedded definitions would hide later remote changes.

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
                if let Ok(config) = serde_json::from_str::<acteon_core::ChainConfig>(&value) {
                    let _ = gateway.set_chain_config(config);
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
    if let Some(ref bridge) = embedding_bridge {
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
                payload_encryptor.as_deref(),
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

    // Spawn audit cleanup background task if audit is enabled.
    let _cleanup_handle = if let Some(ref audit) = audit_store {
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
    } else {
        None
    };

    // Snapshot the SSE broadcast sender before sharing the runtime.
    // `.clone()` here only clones the Arc inside the
    // tokio::broadcast::Sender (cheap, fan-out preserved).
    let bg_stream_tx = gateway.stream_tx().clone();
    let gateway = Arc::new(gateway);

    // Rules directory hot-reload watcher. Mirrors the auth/quotas
    // pattern: debounced (500ms) notify watcher on the configured
    // directory, recursive so changes to nested files trip a
    // reload, runs the same routine `POST /v1/rules/reload` would.
    if config.rules.watch
        && let Some(ref dir) = config.rules.directory
    {
        let dir_path = std::path::PathBuf::from(dir);
        if dir_path.is_dir() {
            let gw = Arc::clone(&gateway);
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
    // Snapshot the Arc<GatewayMetrics> at startup so hot-path metric
    // increments share the same counters. The inner
    // counters are AtomicU64 — no lock needed once we hold the Arc.
    let gateway_metrics = gateway.as_ref().metrics_arc();

    // A2A push-notification delivery worker (Phase 4.2). Subscribes
    // to the gateway's stream broadcast and POSTs every A2A task
    // event to each registered `TaskPushNotificationConfig`. Spawn
    // here, after the gateway is wrapped but before any handlers can
    // emit events, so the subscriber misses nothing.
    let _a2a_push_worker = {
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
        .with_secret_resolver(secret_resolver.clone());
        tokio::spawn(worker.run())
    };

    // Spawn background processor for group flushing and timeout processing.
    // This must be after gateway Arc is created so handlers can dispatch notifications.
    let mut background_consumers = tokio::task::JoinSet::new();
    let background_processor = main_background::spawn_background_processor(
        &config,
        &gateway,
        &group_manager,
        &store,
        bg_stream_tx,
        payload_encryptor.as_ref(),
        &mut background_consumers,
    )?;

    // Create the per-tenant SSE connection limit registry.
    let connection_registry = Arc::new(acteon_server::api::stream::ConnectionRegistry::new(
        config.server.max_sse_connections_per_tenant.unwrap_or(10),
    ));

    let config_snapshot = ConfigSnapshot::from(&config);

    // Build the analytics store if audit is enabled.
    let analytics_store = if let Some(ref audit) = audit_store {
        acteon_server::analytics_factory::create_analytics_store(audit).await
    } else {
        None
    };

    let dispatch_semaphore = Arc::new(tokio::sync::Semaphore::new(
        config.server.max_concurrent_dispatch,
    ));

    // Build the signature verifier from the [signing] config.
    let signature_verifier = if config.signing.enabled {
        let mut keyring = acteon_crypto::signing::Keyring::new();
        for entry in &config.signing.keyring {
            let raw_key = require_decrypt(&entry.public_key, master_key.as_ref())?;
            let vk = if let Some(ref alg_str) = entry.algorithm {
                let alg = acteon_crypto::signing::SigningAlgorithm::parse(alg_str)?;
                acteon_crypto::signing::parse_verifying_key_with_algorithm(
                    &raw_key,
                    alg,
                    &entry.signer_id,
                    &entry.kid,
                )?
            } else {
                acteon_crypto::signing::parse_verifying_key_with_kid(
                    &raw_key,
                    &entry.signer_id,
                    &entry.kid,
                )?
            };
            keyring.insert(vk);
        }
        // If a server signing key is configured, add its public key to the
        // keyring too so the server can verify its own server-originated
        // signatures.
        if let Some(ref sk) = server_signing_key {
            keyring.insert(sk.verifying_key());
        }
        let mut verifier =
            acteon_server::api::SignatureVerifier::new(keyring, config.signing.reject_unsigned);
        // Wire per-key (signer_id, kid) scope restrictions from config.
        for entry in &config.signing.keyring {
            verifier.add_scope(
                &entry.signer_id,
                &entry.kid,
                acteon_server::api::verify::SignerScope {
                    tenants: entry.tenants.clone(),
                    namespaces: entry.namespaces.clone(),
                },
            );
        }
        info!(
            keyring_size = verifier.keyring_len(),
            reject_unsigned = config.signing.reject_unsigned,
            reject_replay = config.signing.reject_replay,
            "action signing enabled"
        );
        Some(Arc::new(verifier))
    } else {
        None
    };

    #[cfg(feature = "swarm")]
    let swarm_registry = swarm_registry_state.clone();

    #[cfg(feature = "bus")]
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

    // Discovery is bounded; publication uncertainty still requires consumer-side
    // call_id deduplication. Shutdown stops admissions before draining delivery.
    #[cfg(feature = "bus")]
    let bus_reconciler_stop = tokio_util::sync::CancellationToken::new();
    #[cfg(feature = "bus")]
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

    // Bootstrap static quotas if a policies_file is configured.
    // Runs once before the router sees its first request so the
    // gateway is warm by then. Failures are logged but don't abort
    // startup — operators can still manage quotas via the API.
    // Warn once if the deprecated template directory fields are set.
    if config.templates.directory.is_some() || config.templates.profiles_directory.is_some() {
        warn!(
            "[server.templates].directory / .profiles_directory are deprecated and ignored — use `manifest_file` instead"
        );
    }

    // Bootstrap static templates if a manifest_file is configured.
    let static_templates = if let Some(ref manifest) = config.templates.manifest_file {
        let path = std::path::PathBuf::from(manifest);
        let nudge = Arc::new(tokio::sync::Notify::new());
        let gw_for_load = gateway.as_ref();
        let state_store_for_load = gw_for_load.state_store().clone();

        match acteon_server::templates_loader::reload_from_file(
            &path,
            &gateway,
            &state_store_for_load,
        )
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
            let gw = Arc::clone(&gateway);
            let store_for_watch = state_store_for_load.clone();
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
    } else {
        None
    };

    let static_quotas = if let Some(ref policies_file) = config.quotas.policies_file {
        let path = std::path::PathBuf::from(policies_file);
        let nudge = Arc::new(tokio::sync::Notify::new());
        let gw_for_load = gateway.as_ref();
        let state_store_for_load = gw_for_load.state_store().clone();

        match acteon_server::quotas_loader::reload_from_file(&path, &gateway, &state_store_for_load)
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
                Arc::clone(&gateway),
                state_store_for_load,
                Arc::clone(&nudge),
            );
            watcher.spawn();
        }
        Some(acteon_server::quotas_loader::StaticQuotasHandle { path, nudge })
    } else {
        None
    };

    #[cfg(feature = "bus")]
    let bus_sessions = Arc::new(acteon_server::bus_sessions::BusSessionRegistry::new(
        config.bus.sessions.clone(),
    )?);
    let agent_driver_runtime = execution_runtime.clone();
    let timeline = acteon_server::timeline_factory::create(
        &config,
        gateway.as_ref().state_store().clone(),
        shared_http_client.clone(),
    )
    .await?;
    let _timeline_maintenance = timeline
        .clone()
        .map(acteon_server::timeline_factory::spawn_maintenance);
    #[cfg(feature = "bus")]
    if let Some(service) = &timeline {
        for source in &service.config.sources {
            let backend = bus_backend
                .clone()
                .ok_or("timeline sources require an enabled bus backend")?;
            let service = Arc::clone(service);
            let source = source.clone();
            tokio::spawn(async move {
                loop {
                    match acteon_timeline::bus::consume(
                        Arc::clone(&service),
                        backend.as_ref(),
                        &source,
                    )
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
    }
    let state = AppState {
        timeline,
        gateway: Arc::clone(&gateway),
        metrics: gateway_metrics,
        audit: audit_store,
        analytics: analytics_store,
        auth: auth_provider,
        execution_authority: execution_runtime,
        rate_limiter,
        embedding: embedding_bridge
            .as_ref()
            .map(|b| Arc::clone(b) as Arc<dyn acteon_rules::EmbeddingEvalSupport>),
        embedding_metrics: embedding_bridge.as_ref().map(|b| b.metrics()),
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
        swarm_registry,
        #[cfg(feature = "bus")]
        bus_backend,
        #[cfg(feature = "bus")]
        bus_schema_validator: acteon_bus::SchemaValidator::new(),
        #[cfg(feature = "bus")]
        bus_sessions: Arc::clone(&bus_sessions),
    };
    let app = acteon_server::api::router(state);

    // Resolve the bind address (CLI overrides take precedence).
    let host = cli.host.unwrap_or(config.server.host);
    let port = cli.port.unwrap_or(config.server.port);
    let addr = format!("{host}:{port}");

    let listener = tokio::net::TcpListener::bind(&addr).await?;

    let start_agent_driver = || {
        agent_driver_runtime
            .as_ref()
            .zip(config.execution_authority.as_ref())
            .map(|(runtime, authority)| runtime.spawn_agent_driver(&authority.agent_driver))
            .transpose()
            .map(Option::flatten)
    };
    let tls_config = if config.tls.enabled {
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
        let pq_mode =
            acteon_crypto::tls::PostQuantumTlsMode::parse(&config.tls.server.post_quantum)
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
        Some(tls)
    } else {
        info!(address = %addr, "acteon-server listening");
        None
    };
    let agent_service_driver = start_agent_driver()?;
    let shutdown = acteon_server::serving::Shutdown::new(Duration::from_secs(
        config.server.shutdown_timeout_seconds,
    ));
    let server = acteon_server::serving::serve(listener, app, tls_config, shutdown.clone());
    tokio::pin!(server);
    let finished = tokio::select! {
        () = shutdown_signal() => None,
        result = &mut server => Some(result),
    };
    shutdown.begin();

    // Signal every producer before awaiting any drain. HTTP/SSE connections and
    // workers all consume the same deadline, including after a listener error.
    if let Some((shutdown_tx, _)) = &background_processor {
        let _ = shutdown_tx.try_send(());
    }
    if let Some(driver) = &agent_service_driver {
        driver.begin_shutdown();
    }
    #[cfg(feature = "bus")]
    {
        bus_reconciler_stop.cancel();
        bus_sessions.begin_shutdown();
    }
    let drain_server = async {
        match finished {
            Some(result) => result,
            None => server.await,
        }
    };
    let drain_background = async {
        if let Some((_, handle)) = background_processor {
            shutdown.join(handle).await;
        }
        shutdown.drain(&mut background_consumers).await;
    };
    let drain_bus = async {
        #[cfg(feature = "bus")]
        {
            if let Some(handle) = bus_reconciler_handle {
                shutdown.join(handle).await;
            }
            if tokio::time::timeout_at(shutdown.deadline(), bus_sessions.shutdown())
                .await
                .is_err()
            {
                warn!("bus sessions exceeded shared shutdown deadline");
            }
        }
    };
    let drain_driver = async {
        if let Some(driver) = agent_service_driver {
            driver.shutdown(shutdown.remaining()).await;
        }
    };
    let (server_result, (), (), ()) =
        tokio::join!(drain_server, drain_background, drain_bus, drain_driver,);

    // No new HTTP work can create audit tasks after the transport has drained.
    if tokio::time::timeout_at(shutdown.deadline(), gateway.shutdown())
        .await
        .is_err()
    {
        warn!("audit tasks exceeded shared shutdown deadline");
    }
    telemetry_guard.shutdown_with_timeout(shutdown.remaining());
    server_result?;

    info!("acteon-server shut down");
    Ok(())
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
