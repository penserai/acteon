//! Gateway extension wiring helpers extracted from `main.rs`.

use std::sync::Arc;
use std::time::Duration;

use tracing::info;

use acteon_audit::AuditStore;
use acteon_core::{
    BranchCondition, BranchOperator, ChainConfig, ChainFailurePolicy, ChainNotificationTarget,
    ChainStepConfig, DispatchStepConfig, StepFailurePolicy,
};
use acteon_gateway::GatewayBuilder;
use acteon_server::auth::crypto::MasterKey;
use acteon_server::config::ActeonConfig;

use crate::require_decrypt;

/// Parse the optional server-side action signing key from `[signing]`.
pub(crate) fn parse_server_signing_key(
    config: &ActeonConfig,
    master_key: Option<&MasterKey>,
) -> Result<Option<Arc<acteon_crypto::signing::ActionSigningKey>>, Box<dyn std::error::Error>> {
    if !config.signing.enabled {
        return Ok(None);
    }
    let Some(ref server_key_raw) = config.signing.server_key else {
        return Ok(None);
    };
    let decrypted = require_decrypt(server_key_raw, master_key)?;
    let server_signer_id = config
        .signing
        .server_signer_id
        .as_deref()
        .unwrap_or("acteon-server");
    let sk = if let Some(ref alg_str) = config.signing.server_key_algorithm {
        let alg = acteon_crypto::signing::SigningAlgorithm::parse(alg_str)?;
        acteon_crypto::signing::parse_signing_key_with_algorithm(&decrypted, alg, server_signer_id)?
    } else {
        acteon_crypto::signing::parse_signing_key(&decrypted, server_signer_id)?
    };
    Ok(Some(Arc::new(sk)))
}

pub(crate) struct WiredGatewayExtensions {
    pub builder: GatewayBuilder,
    pub embedding_bridge: Option<Arc<acteon_embedding::EmbeddingBridge>>,
}

/// Minimum HMAC-SHA256 approval secret length in bytes (256 bits).
const MIN_APPROVAL_SECRET_BYTES: usize = 32;

fn wire_approval_keys(
    mut builder: GatewayBuilder,
    config: &ActeonConfig,
    master_key: Option<&MasterKey>,
) -> Result<GatewayBuilder, Box<dyn std::error::Error>> {
    if let Some(ref key_configs) = config.server.approval_keys {
        if key_configs.is_empty() {
            return Err("server.approval_keys must contain at least one key".into());
        }
        let keys: Vec<acteon_gateway::ApprovalKey> = key_configs
            .iter()
            .map(|kc| {
                let decrypted = require_decrypt(&kc.secret, master_key)
                    .map_err(|e| format!("failed to decrypt approval_keys id={}: {e}", kc.id))?;
                let secret = hex::decode(decrypted.trim())
                    .map_err(|e| format!("invalid hex in approval_keys id={}: {e}", kc.id))?;
                if secret.len() < MIN_APPROVAL_SECRET_BYTES {
                    return Err(format!(
                        "approval_keys id={} secret must be at least {MIN_APPROVAL_SECRET_BYTES} bytes (got {})",
                        kc.id,
                        secret.len()
                    ));
                }
                Ok(acteon_gateway::ApprovalKey {
                    kid: kc.id.clone(),
                    secret,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        builder = builder.approval_keys(acteon_gateway::ApprovalKeySet::new(keys));
    } else if let Some(ref secret_raw) = config.server.approval_secret {
        let decrypted = require_decrypt(secret_raw, master_key)?;
        let secret = hex::decode(decrypted.trim())
            .map_err(|e| format!("invalid approval_secret hex: {e}"))?;
        if secret.len() < MIN_APPROVAL_SECRET_BYTES {
            return Err(format!(
                "approval_secret must be at least {MIN_APPROVAL_SECRET_BYTES} bytes (got {})",
                secret.len()
            )
            .into());
        }
        builder = builder.approval_secret(secret);
    }
    Ok(builder)
}

fn wire_llm_guardrail<F>(
    mut builder: GatewayBuilder,
    config: &ActeonConfig,
    master_key: Option<&MasterKey>,
    http_builder: &F,
) -> Result<GatewayBuilder, Box<dyn std::error::Error>>
where
    F: Fn() -> Result<reqwest::ClientBuilder, acteon_crypto::tls::TlsError>,
{
    if !config.llm_guardrail.enabled {
        return Ok(builder);
    }
    let api_key = require_decrypt(&config.llm_guardrail.api_key, master_key)?;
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
    Ok(builder)
}

fn wire_embedding_provider<F>(
    mut builder: GatewayBuilder,
    config: &ActeonConfig,
    master_key: Option<&MasterKey>,
    http_builder: &F,
) -> Result<WiredGatewayExtensions, Box<dyn std::error::Error>>
where
    F: Fn() -> Result<reqwest::ClientBuilder, acteon_crypto::tls::TlsError>,
{
    if !config.embedding.enabled {
        return Ok(WiredGatewayExtensions {
            builder,
            embedding_bridge: None,
        });
    }
    let api_key = require_decrypt(&config.embedding.api_key, master_key)?;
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
    let provider =
        acteon_embedding::HttpEmbeddingProvider::with_client(embedding_config, embedding_client);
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
    builder = builder
        .embedding_support(Arc::clone(&bridge) as Arc<dyn acteon_rules::EmbeddingEvalSupport>);
    info!(
        model = %config.embedding.model,
        fail_open = config.embedding.fail_open,
        "embedding provider enabled for semantic routing"
    );
    Ok(WiredGatewayExtensions {
        builder,
        embedding_bridge: Some(bridge),
    })
}

fn wire_wasm_runtime(
    mut builder: GatewayBuilder,
    config: &ActeonConfig,
) -> Result<GatewayBuilder, Box<dyn std::error::Error>> {
    if !config.wasm.enabled {
        return Ok(builder);
    }
    let wasm_runtime_config = acteon_wasm_runtime::config::WasmRuntimeConfig {
        enabled: true,
        plugin_dir: config.wasm.plugin_dir.clone(),
        default_memory_limit_bytes: config.wasm.default_memory_limit_bytes,
        default_timeout_ms: config.wasm.default_timeout_ms,
    };
    let registry = acteon_wasm_runtime::WasmPluginRegistry::new(wasm_runtime_config)
        .map_err(|e| format!("failed to create WASM runtime: {e}"))?;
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
    Ok(builder)
}

fn wire_compliance(
    mut builder: GatewayBuilder,
    config: &ActeonConfig,
) -> Result<GatewayBuilder, Box<dyn std::error::Error>> {
    if !config.compliance.is_active() {
        return Ok(builder);
    }
    let compliance = config.compliance.to_compliance_config();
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
    Ok(builder)
}

/// Wire approval keys, LLM guardrail, embedding provider, WASM runtime,
/// compliance, task chains, audit store, and circuit breakers onto `builder`.
pub(crate) fn wire_gateway_extensions<F>(
    builder: GatewayBuilder,
    config: &ActeonConfig,
    master_key: Option<&MasterKey>,
    audit_store: Option<&Arc<dyn AuditStore>>,
    http_builder: &F,
) -> Result<WiredGatewayExtensions, Box<dyn std::error::Error>>
where
    F: Fn() -> Result<reqwest::ClientBuilder, acteon_crypto::tls::TlsError>,
{
    let builder = wire_approval_keys(builder, config, master_key)?;
    let builder = wire_llm_guardrail(builder, config, master_key, http_builder)?;
    let WiredGatewayExtensions {
        builder,
        embedding_bridge,
    } = wire_embedding_provider(builder, config, master_key, http_builder)?;
    let builder = wire_wasm_runtime(builder, config)?;
    let builder = wire_compliance(builder, config)?;
    let mut builder = wire_chain_definitions(builder, config)?;

    if let Some(audit) = audit_store {
        builder = builder
            .audit(Arc::clone(audit))
            .audit_store_payload(config.audit.store_payload);
        if let Some(ttl) = config.audit.ttl_seconds {
            builder = builder.audit_ttl_seconds(ttl);
        }
    }

    builder = wire_circuit_breakers(builder, config);
    Ok(WiredGatewayExtensions {
        builder,
        embedding_bridge,
    })
}

fn build_chain_step_from_toml(
    chain_name: &str,
    step_toml: &acteon_server::config::ChainStepConfigToml,
) -> Result<ChainStepConfig, Box<dyn std::error::Error>> {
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
                "chain '{chain_name}' step '{}' sets dispatch with {}; step kinds are mutually exclusive",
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
    Ok(step)
}

fn wire_chain_definitions(
    mut builder: GatewayBuilder,
    config: &ActeonConfig,
) -> Result<GatewayBuilder, Box<dyn std::error::Error>> {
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
            let step = build_chain_step_from_toml(&chain_toml.name, step_toml)?;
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
    Ok(builder)
}

fn wire_circuit_breakers(mut builder: GatewayBuilder, config: &ActeonConfig) -> GatewayBuilder {
    if !config.circuit_breaker.enabled {
        return builder;
    }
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
    builder
}

/// Wire pre-dispatch enrichment configs onto `builder`.
pub(crate) fn wire_enrichments(
    mut builder: GatewayBuilder,
    config: &ActeonConfig,
) -> GatewayBuilder {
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
    builder
}
