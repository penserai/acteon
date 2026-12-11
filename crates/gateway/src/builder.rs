use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use acteon_audit::store::AuditStore;
use acteon_core::{ChainConfig, StateMachineConfig};
use acteon_executor::{DeadLetterSink, ExecutorConfig, dlq::store::StateDeadLetterSink};
use acteon_provider::{DynProvider, ProviderRegistry};
use acteon_rules::{Rule, RuleEngine};
use acteon_state::{DistributedLock, StateStore};
use tokio_util::task::TaskTracker;

use acteon_core::EnrichmentConfig;
use acteon_crypto::PayloadEncryptor;
use acteon_llm::LlmEvaluator;
use acteon_provider::ResourceLookup;

use crate::circuit_breaker::{CircuitBreakerConfig, CircuitBreakerRegistry};
use crate::error::GatewayError;
use crate::gateway::{ApprovalKeySet, Gateway};
use crate::group_manager::GroupManager;
use crate::metrics::GatewayMetrics;

/// Fluent builder for constructing a [`Gateway`] instance.
///
/// At minimum, a [`StateStore`] and [`DistributedLock`] implementation must
/// be supplied. All other fields have sensible defaults (empty rules, empty
/// providers, default executor config).
pub struct GatewayBuilder {
    workflow_context_store: Option<Arc<acteon_governance::context::TrustedContextStore>>,
    clock: Arc<dyn acteon_time::Clock>,
    state: Option<Arc<dyn StateStore>>,
    lock: Option<Arc<dyn DistributedLock>>,
    rules: Vec<Rule>,
    providers: ProviderRegistry,
    executor_config: ExecutorConfig,
    provider_execution: Option<Arc<dyn acteon_executor::ProviderExecutionMediator>>,
    environment: HashMap<String, String>,
    audit: Option<Arc<dyn AuditStore>>,
    audit_ttl_seconds: Option<u64>,
    audit_store_payload: bool,
    dlq: Option<Arc<dyn DeadLetterSink>>,
    dlq_enabled: bool,
    dlq_retention: Option<Duration>,
    state_machines: HashMap<String, StateMachineConfig>,
    group_manager: Option<Arc<GroupManager>>,
    external_url: Option<String>,
    approval_secret: Option<Vec<u8>>,
    approval_keys: Option<ApprovalKeySet>,
    llm_evaluator: Option<Arc<dyn LlmEvaluator>>,
    llm_policy: String,
    llm_policies: HashMap<String, String>,
    llm_fail_open: bool,
    chains: HashMap<String, ChainConfig>,
    completed_chain_ttl: Option<Duration>,
    embedding: Option<Arc<dyn acteon_rules::EmbeddingEvalSupport>>,
    default_timezone: Option<String>,
    circuit_breaker_default: Option<CircuitBreakerConfig>,
    circuit_breaker_overrides: HashMap<String, CircuitBreakerConfig>,
    stream_buffer_size: usize,
    quota_policies: Vec<acteon_core::QuotaPolicy>,
    retention_policies: HashMap<String, acteon_core::RetentionPolicy>,
    payload_encryptor: Option<Arc<PayloadEncryptor>>,
    server_signing_key: Option<Arc<acteon_crypto::signing::ActionSigningKey>>,
    wasm_runtime: Option<Arc<dyn acteon_wasm_runtime::WasmPluginRuntime>>,
    compliance_config: Option<acteon_core::ComplianceConfig>,
    enrichments: Vec<EnrichmentConfig>,
    resource_lookups: HashMap<String, Arc<dyn ResourceLookup>>,
    templates: HashMap<(String, String), HashMap<String, acteon_core::Template>>,
    template_profiles: HashMap<(String, String), HashMap<String, acteon_core::TemplateProfile>>,
    silences: Vec<acteon_core::Silence>,
    time_intervals: Vec<acteon_core::TimeInterval>,
    max_inline_bytes: u64,
    max_attachments_per_action: usize,
}

impl GatewayBuilder {
    /// Require verified root provenance for workflows on this gateway. This
    /// integrity profile is not current permit/effect enforcement. External
    /// workers still need governed effect adapters. Do not enable against old
    /// durable work without explicit migration/parking.
    #[must_use]
    pub fn workflow_context_store(
        mut self,
        store: Arc<acteon_governance::context::TrustedContextStore>,
    ) -> Self {
        self.workflow_context_store = Some(store);
        self
    }
    /// Set the server signing key used to sign server-originated actions
    /// (chain steps, recurring actions, DLQ replays).
    #[must_use]
    pub fn server_signing_key(
        mut self,
        key: Arc<acteon_crypto::signing::ActionSigningKey>,
    ) -> Self {
        self.server_signing_key = Some(key);
        self
    }

    /// Create a new builder with all optional fields set to their defaults.
    pub fn new() -> Self {
        Self {
            workflow_context_store: None,
            clock: Arc::new(acteon_time::SystemClock::default()),
            state: None,
            lock: None,
            rules: Vec::new(),
            providers: ProviderRegistry::new(),
            executor_config: ExecutorConfig::default(),
            provider_execution: None,
            environment: HashMap::new(),
            audit: None,
            audit_ttl_seconds: None,
            audit_store_payload: true,
            dlq: None,
            dlq_enabled: false,
            dlq_retention: None,
            state_machines: HashMap::new(),
            group_manager: None,
            external_url: None,
            approval_secret: None,
            approval_keys: None,
            llm_evaluator: None,
            llm_policy: String::new(),
            llm_policies: HashMap::new(),
            // Fail closed by default: when the LLM evaluator errors,
            // deny the action rather than silently letting it
            // through. Operators who explicitly accept the bypass
            // risk can flip this with `.llm_fail_open(true)`.
            llm_fail_open: false,
            chains: HashMap::new(),
            completed_chain_ttl: None,
            embedding: None,
            default_timezone: None,
            circuit_breaker_default: None,
            circuit_breaker_overrides: HashMap::new(),
            stream_buffer_size: 1024,
            quota_policies: Vec::new(),
            retention_policies: HashMap::new(),
            payload_encryptor: None,
            server_signing_key: None,
            wasm_runtime: None,
            compliance_config: None,
            enrichments: Vec::new(),
            resource_lookups: HashMap::new(),
            templates: HashMap::new(),
            template_profiles: HashMap::new(),
            silences: Vec::new(),
            time_intervals: Vec::new(),
            max_inline_bytes: 5_242_880,
            max_attachments_per_action: 10,
        }
    }

    /// Set the shared clock for gateway decisions and executor timers.
    ///
    /// Memory state and locks must be constructed with the same clock. Remote
    /// database TTLs keep their server clocks and cannot be virtualized by this.
    #[must_use]
    pub fn clock(mut self, clock: Arc<dyn acteon_time::Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Set the state store implementation.
    #[must_use]
    pub fn state(mut self, store: Arc<dyn StateStore>) -> Self {
        self.state = Some(store);
        self
    }

    /// Set the distributed lock implementation.
    #[must_use]
    pub fn lock(mut self, lock: Arc<dyn DistributedLock>) -> Self {
        self.lock = Some(lock);
        self
    }

    /// Set the rules to be evaluated by the gateway's rule engine.
    #[must_use]
    pub fn rules(mut self, rules: Vec<Rule>) -> Self {
        self.rules = rules;
        self
    }

    /// Register a provider with the gateway.
    #[must_use]
    pub fn provider(mut self, provider: Arc<dyn DynProvider>) -> Self {
        self.providers.register(provider);
        self
    }

    /// Set the executor configuration (retries, concurrency, timeouts).
    #[must_use]
    pub fn executor_config(mut self, config: ExecutorConfig) -> Self {
        self.executor_config = config;
        self
    }

    /// Install the common selected-provider execution boundary. The host
    /// implementation must authenticate original provenance and mediate all
    /// attempts. Its refusal never invokes the compatibility executor.
    #[must_use]
    pub fn provider_execution_mediator(
        mut self,
        mediator: Arc<dyn acteon_executor::ProviderExecutionMediator>,
    ) -> Self {
        self.provider_execution = Some(mediator);
        self
    }

    /// Add a single environment variable for rule evaluation.
    #[must_use]
    pub fn env_var(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.environment.insert(key.into(), value.into());
        self
    }

    /// Set the audit store for recording dispatch events.
    #[must_use]
    pub fn audit(mut self, store: Arc<dyn AuditStore>) -> Self {
        self.audit = Some(store);
        self
    }

    /// Set the TTL (in seconds) for audit records.
    #[must_use]
    pub fn audit_ttl_seconds(mut self, seconds: u64) -> Self {
        self.audit_ttl_seconds = Some(seconds);
        self
    }

    /// Set whether to store the action payload in audit records.
    #[must_use]
    pub fn audit_store_payload(mut self, store: bool) -> Self {
        self.audit_store_payload = store;
        self
    }

    /// Enable the dead-letter queue for failed actions.
    ///
    /// When enabled, actions that exhaust all retry attempts are stored in the
    /// DLQ for later inspection or reprocessing. The default sink uses the
    /// configured state backend. Use [`dlq_sink`](Self::dlq_sink) for a custom sink.
    #[must_use]
    pub fn dlq_enabled(mut self, enabled: bool) -> Self {
        self.dlq_enabled = enabled;
        self
    }

    /// Set a custom dead-letter queue sink.
    ///
    /// This also enables the DLQ. Use this to provide a persistent DLQ
    /// implementation (e.g., Redis, `PostgreSQL`).
    #[must_use]
    pub fn dlq_sink(mut self, sink: Arc<dyn DeadLetterSink>) -> Self {
        self.dlq = Some(sink);
        self.dlq_enabled = true;
        self
    }

    /// Set how long available entries in the built-in DLQ are retained.
    ///
    /// Custom [`DeadLetterSink`] implementations own their persistence and
    /// retention policy. Durable A2A callback failures require an explicit
    /// operator resolution and do not use this age-based policy.
    #[must_use]
    pub fn dlq_retention(mut self, retention: Duration) -> Self {
        self.dlq_retention = Some(retention);
        self
    }

    /// Register a state machine configuration.
    #[must_use]
    pub fn state_machine(mut self, config: StateMachineConfig) -> Self {
        self.state_machines.insert(config.name.clone(), config);
        self
    }

    /// Set a shared group manager.
    ///
    /// Use this when you need to share the group manager with a
    /// [`BackgroundProcessor`](crate::background::BackgroundProcessor) for
    /// automatic group flushing.
    #[must_use]
    pub fn group_manager(mut self, manager: Arc<GroupManager>) -> Self {
        self.group_manager = Some(manager);
        self
    }

    /// Set the external URL for building approval links.
    ///
    /// This URL is used to construct approve/reject URLs in approval
    /// notifications. If not set, defaults to `http://localhost:8080`.
    #[must_use]
    pub fn external_url(mut self, url: impl Into<String>) -> Self {
        self.external_url = Some(url.into());
        self
    }

    /// Set the HMAC secret used to sign approval URLs.
    ///
    /// If not set, a random 32-byte secret is generated automatically.
    /// Pass a stable secret for approval URLs that survive server restarts.
    ///
    /// For key rotation support, use [`approval_keys`](Self::approval_keys) instead.
    #[must_use]
    pub fn approval_secret(mut self, secret: impl Into<Vec<u8>>) -> Self {
        self.approval_secret = Some(secret.into());
        self
    }

    /// Set the HMAC key set used to sign and verify approval URLs.
    ///
    /// The first key in the set is the current signing key. All keys are
    /// tried during verification, enabling zero-downtime key rotation.
    /// This takes precedence over [`approval_secret`](Self::approval_secret).
    #[must_use]
    pub fn approval_keys(mut self, keys: ApprovalKeySet) -> Self {
        self.approval_keys = Some(keys);
        self
    }

    /// Set the LLM evaluator for guardrail checks.
    ///
    /// When set, actions that pass rule evaluation are additionally checked
    /// by the LLM before execution. Actions already denied or suppressed by
    /// rules skip the LLM call.
    #[must_use]
    pub fn llm_evaluator(mut self, evaluator: Arc<dyn LlmEvaluator>) -> Self {
        self.llm_evaluator = Some(evaluator);
        self
    }

    /// Set the policy prompt sent to the LLM guardrail.
    #[must_use]
    pub fn llm_policy(mut self, policy: impl Into<String>) -> Self {
        self.llm_policy = policy.into();
        self
    }

    /// Set per-action-type LLM policy overrides.
    ///
    /// Keys are action type strings, values are policy prompts.
    /// These take precedence over the global policy but are overridden
    /// by per-rule metadata `llm_policy` entries.
    #[must_use]
    pub fn llm_policies(mut self, policies: HashMap<String, String>) -> Self {
        self.llm_policies = policies;
        self
    }

    /// Set whether the LLM guardrail fails open (default: `false`).
    ///
    /// When `false` (the default, fail-closed), LLM evaluation errors
    /// cause the action to be denied — the guardrail is treated as a
    /// hard gate that must succeed for the action to proceed. This is
    /// the safer default for security-oriented deployments because an
    /// attacker who can force evaluator timeouts (oversized prompts,
    /// upstream slowness) cannot quietly bypass the check.
    ///
    /// When `true` (fail-open), evaluator errors allow the action
    /// through. Use this when availability matters more than the
    /// guarantee that every action was evaluated — for example, when
    /// the guardrail is an advisory check on a low-stakes flow.
    #[must_use]
    pub fn llm_fail_open(mut self, fail_open: bool) -> Self {
        self.llm_fail_open = fail_open;
        self
    }

    /// Register a task chain configuration.
    #[must_use]
    pub fn chain(mut self, config: ChainConfig) -> Self {
        self.chains.insert(config.name.clone(), config);
        self
    }

    /// Set the TTL for completed/failed/cancelled chain state records.
    ///
    /// After a chain reaches a terminal status, its state record is kept for
    /// this duration for audit purposes. If not set, terminal chain state
    /// persists indefinitely.
    #[must_use]
    pub fn completed_chain_ttl(mut self, ttl: Duration) -> Self {
        self.completed_chain_ttl = Some(ttl);
        self
    }

    /// Set the embedding support for semantic matching in rule conditions.
    #[must_use]
    pub fn embedding_support(
        mut self,
        support: Arc<dyn acteon_rules::EmbeddingEvalSupport>,
    ) -> Self {
        self.embedding = Some(support);
        self
    }

    /// Set the default IANA timezone for time-based rule conditions.
    ///
    /// When set, `time.*` fields use this timezone unless a rule provides
    /// its own `timezone` override. If not set, UTC is used.
    #[must_use]
    pub fn default_timezone(mut self, tz: impl Into<String>) -> Self {
        self.default_timezone = Some(tz.into());
        self
    }

    /// Enable circuit breakers for all registered providers with the given
    /// default configuration.
    ///
    /// Individual providers can be overridden with
    /// [`circuit_breaker_provider`](Self::circuit_breaker_provider).
    #[must_use]
    pub fn circuit_breaker(mut self, config: CircuitBreakerConfig) -> Self {
        self.circuit_breaker_default = Some(config);
        self
    }

    /// Set a per-provider circuit breaker configuration override.
    ///
    /// This also enables circuit breakers (equivalent to calling
    /// [`circuit_breaker`](Self::circuit_breaker) with default settings
    /// if not already enabled).
    #[must_use]
    pub fn circuit_breaker_provider(
        mut self,
        provider: impl Into<String>,
        config: CircuitBreakerConfig,
    ) -> Self {
        if self.circuit_breaker_default.is_none() {
            self.circuit_breaker_default = Some(CircuitBreakerConfig::default());
        }
        self.circuit_breaker_overrides
            .insert(provider.into(), config);
        self
    }

    /// Set the buffer size for the SSE broadcast channel (default: 1024).
    ///
    /// This controls how many events the broadcast channel can hold before
    /// slow subscribers start missing events (receiving a lagged error).
    #[must_use]
    pub fn stream_buffer_size(mut self, size: usize) -> Self {
        self.stream_buffer_size = size;
        self
    }

    /// Register a quota policy for a tenant.
    ///
    /// Multiple policies may coexist for the same `(namespace, tenant)`
    /// pair as long as they target different providers (one generic
    /// policy with `provider: None` plus any number of provider-scoped
    /// policies). Adding a policy with the same `id` as an existing
    /// one replaces it; otherwise it is appended.
    #[must_use]
    pub fn quota_policy(mut self, policy: acteon_core::QuotaPolicy) -> Self {
        if let Some(slot) = self.quota_policies.iter_mut().find(|p| p.id == policy.id) {
            *slot = policy;
        } else {
            self.quota_policies.push(policy);
        }
        self
    }

    /// Register an explicit embedded retention override for a tenant.
    /// Persisted policies remain authoritative when no local override exists.
    ///
    /// The policy is keyed by `"namespace:tenant"`. Multiple policies for the
    /// same tenant replace the previous one.
    #[must_use]
    pub fn retention_policy(mut self, policy: acteon_core::RetentionPolicy) -> Self {
        let key = format!("{}:{}", policy.namespace, policy.tenant);
        self.retention_policies.insert(key, policy);
        self
    }

    /// Set all retention policies at once (replaces any previously added).
    #[must_use]
    pub fn retention_policies(mut self, policies: Vec<acteon_core::RetentionPolicy>) -> Self {
        self.retention_policies = policies
            .into_iter()
            .map(|p| (format!("{}:{}", p.namespace, p.tenant), p))
            .collect();
        self
    }

    /// Set the payload encryptor for encrypting action payloads at rest.
    ///
    /// When set, the gateway encrypts payload-carrying state values before
    /// writing to the state store and decrypts them on read. This protects
    /// scheduled actions, chain state, approval records, and recurring actions.
    #[must_use]
    pub fn payload_encryptor(mut self, enc: Arc<PayloadEncryptor>) -> Self {
        self.payload_encryptor = Some(enc);
        self
    }

    /// Set the WASM plugin runtime for evaluating `WasmCall` expressions in rules.
    ///
    /// When set, rules containing `wasm()` conditions can invoke registered
    /// WASM plugins as part of condition evaluation.
    #[must_use]
    pub fn wasm_runtime(
        mut self,
        runtime: Arc<dyn acteon_wasm_runtime::WasmPluginRuntime>,
    ) -> Self {
        self.wasm_runtime = Some(runtime);
        self
    }

    /// Set the compliance configuration for the gateway.
    ///
    /// When set, enables compliance features such as synchronous audit writes,
    /// immutable audit records, and `SHA-256` hash chaining.
    #[must_use]
    pub fn compliance_config(mut self, config: acteon_core::ComplianceConfig) -> Self {
        self.compliance_config = Some(config);
        self
    }

    /// Register a pre-dispatch enrichment configuration.
    ///
    /// Enrichments are applied in order before rule evaluation. Each enrichment
    /// calls a [`ResourceLookup`] provider to fetch external state and merge it
    /// into the action payload.
    #[must_use]
    pub fn enrichment(mut self, config: EnrichmentConfig) -> Self {
        self.enrichments.push(config);
        self
    }

    /// Register a resource lookup provider for pre-dispatch enrichment.
    ///
    /// The name should match the `lookup_provider` field in enrichment configs.
    #[must_use]
    pub fn resource_lookup(
        mut self,
        name: impl Into<String>,
        lookup: Arc<dyn ResourceLookup>,
    ) -> Self {
        self.resource_lookups.insert(name.into(), lookup);
        self
    }

    /// Register a payload template.
    ///
    /// Templates are stored in a nested map keyed by `(namespace, tenant)` → `name`.
    /// Duplicate names for the same scope replace the previous template.
    /// These are local definitions that override durable records and survive sync.
    #[must_use]
    pub fn template(mut self, template: acteon_core::Template) -> Self {
        let scope = (template.namespace.clone(), template.tenant.clone());
        self.templates
            .entry(scope)
            .or_default()
            .insert(template.name.clone(), template);
        self
    }

    /// Register a template profile.
    ///
    /// Profiles are stored in a nested map keyed by `(namespace, tenant)` → `name`.
    /// Duplicate names for the same scope replace the previous profile.
    /// These are local definitions that override durable records and survive sync.
    #[must_use]
    pub fn template_profile(mut self, profile: acteon_core::TemplateProfile) -> Self {
        let scope = (profile.namespace.clone(), profile.tenant.clone());
        self.template_profiles
            .entry(scope)
            .or_default()
            .insert(profile.name.clone(), profile);
        self
    }

    /// Set the maximum allowed size for a single attachment after `base64` decoding (default: 5 MB).
    #[must_use]
    pub fn max_inline_bytes(mut self, max: u64) -> Self {
        self.max_inline_bytes = max;
        self
    }

    /// Set the maximum number of attachments per action (default: 10).
    #[must_use]
    pub fn max_attachments_per_action(mut self, max: usize) -> Self {
        self.max_attachments_per_action = max;
        self
    }

    /// Set all quota policies at once (replaces any previously added).
    #[must_use]
    pub fn quota_policies(mut self, policies: Vec<acteon_core::QuotaPolicy>) -> Self {
        self.quota_policies = policies;
        self
    }

    /// Configure local silences. They survive distributed refreshes and override
    /// durable definitions with the same scope and ID. For shared configuration,
    /// use the durable mutation API instead of registering local definitions.
    #[must_use]
    pub fn silences(mut self, silences: Vec<acteon_core::Silence>) -> Self {
        self.silences = silences;
        self
    }

    /// Configure local time intervals. They survive distributed refreshes and
    /// override durable definitions with the same scope and name.
    #[must_use]
    pub fn time_intervals(mut self, intervals: Vec<acteon_core::TimeInterval>) -> Self {
        self.time_intervals = intervals;
        self
    }

    /// Validate quota policies and bucket them by `"namespace:tenant"`.
    ///
    /// Each bucket may hold a generic policy plus any number of
    /// per-provider policies (capped at
    /// [`acteon_core::MAX_POLICIES_PER_BUCKET`] to prevent
    /// policy-explosion `DoS`), all of which are evaluated together
    /// per dispatch at runtime.
    ///
    /// Every policy must pass [`acteon_core::QuotaPolicy::validate_scope`]
    /// — this catches colon injection in identifiers, zero-duration
    /// windows, and zero `max_actions` up front so the dispatch
    /// path can rely on the invariants.
    fn validate_and_group_quota_policies(
        policies: Vec<acteon_core::QuotaPolicy>,
    ) -> Result<HashMap<String, Vec<acteon_core::QuotaPolicy>>, GatewayError> {
        type DedupeKey = (String, String, Option<String>, Option<String>, bool);
        for policy in &policies {
            let label = format!(
                "{}:{}{}",
                policy.namespace,
                policy.tenant,
                policy
                    .provider
                    .as_ref()
                    .map(|p| format!(":{p}"))
                    .unwrap_or_default()
            );
            policy.validate_scope().map_err(|e| {
                GatewayError::Configuration(format!("quota policy '{label}' invalid: {e}"))
            })?;
        }
        // Reject duplicate (ns, tenant, provider, principal,
        // per_principal) tuples — operators should pick exactly one
        // policy per scope; silent override would be surprising.
        // `per_principal` is part of the key because a shared-bucket
        // unscoped policy and a per-caller-bucket unscoped policy are
        // semantically distinct ("10k/day total" vs "100/day per
        // user") and operators legitimately want both to coexist.
        let mut seen: HashMap<DedupeKey, String> = HashMap::new();
        for policy in &policies {
            let key = (
                policy.namespace.clone(),
                policy.tenant.clone(),
                policy.provider.clone(),
                policy.principal.clone(),
                policy.per_principal,
            );
            if let Some(existing_id) = seen.get(&key) {
                return Err(GatewayError::Configuration(format!(
                    "duplicate quota policy for (namespace={}, tenant={}, provider={:?}, principal={:?}, per_principal={}): ids {existing_id} and {}",
                    policy.namespace,
                    policy.tenant,
                    policy.provider,
                    policy.principal,
                    policy.per_principal,
                    policy.id
                )));
            }
            seen.insert(key, policy.id.clone());
        }

        let mut buckets: HashMap<String, Vec<acteon_core::QuotaPolicy>> = HashMap::new();
        for policy in policies {
            let key = format!("{}:{}", policy.namespace, policy.tenant);
            let bucket = buckets.entry(key.clone()).or_default();
            if bucket.len() >= acteon_core::MAX_POLICIES_PER_BUCKET {
                return Err(GatewayError::Configuration(format!(
                    "quota bucket '{key}' exceeds the per-tenant policy cap of {}",
                    acteon_core::MAX_POLICIES_PER_BUCKET
                )));
            }
            bucket.push(policy);
        }
        Ok(buckets)
    }

    /// Build and validate the circuit breaker registry if a default config is provided.
    fn build_circuit_breaker_registry(
        default: Option<CircuitBreakerConfig>,
        overrides: &HashMap<String, CircuitBreakerConfig>,
        providers: &ProviderRegistry,
        store: Arc<dyn StateStore>,
        lock: Arc<dyn DistributedLock>,
    ) -> Result<Option<CircuitBreakerRegistry>, GatewayError> {
        let Some(default_config) = default else {
            return Ok(None);
        };
        let mut registry = CircuitBreakerRegistry::new(store, lock);
        let provider_names: Vec<String> = providers
            .list()
            .iter()
            .map(std::string::ToString::to_string)
            .collect();
        for name in &provider_names {
            let config = overrides
                .get(name.as_str())
                .cloned()
                .unwrap_or_else(|| default_config.clone());

            config.validate().map_err(|e| {
                GatewayError::Configuration(format!("circuit breaker config for '{name}': {e}"))
            })?;

            if let Some(ref fallback) = config.fallback_provider {
                if fallback == name {
                    return Err(GatewayError::Configuration(format!(
                        "circuit breaker for '{name}' has self-referencing fallback"
                    )));
                }
                if !provider_names.iter().any(|p| p == fallback) {
                    return Err(GatewayError::Configuration(format!(
                        "circuit breaker for '{name}' references unknown fallback provider '{fallback}'"
                    )));
                }
            }

            registry.register(name.as_str(), config);
        }

        // Detect cycles in fallback chains (e.g., A→B→C→A).
        // Build a map of provider → fallback for chain walking.
        let fallback_map: HashMap<&str, &str> = registry
            .providers()
            .into_iter()
            .filter_map(|name| {
                registry
                    .get(name)
                    .and_then(|cb| cb.config().fallback_provider.as_deref())
                    .map(|fb| (name, fb))
            })
            .collect();

        for start in fallback_map.keys() {
            let mut visited = std::collections::HashSet::new();
            visited.insert(*start);
            let mut current = *start;
            while let Some(&next) = fallback_map.get(current) {
                if !visited.insert(next) {
                    return Err(GatewayError::Configuration(format!(
                        "circuit breaker fallback chain contains a cycle: {start} → … → {next} → …"
                    )));
                }
                current = next;
            }
        }

        Ok(Some(registry))
    }

    /// Build the optional DLQ (wrapped with encryption if configured) and the
    /// configured [`acteon_executor::ActionExecutor`].
    fn build_dlq_and_executor(
        dlq_enabled: bool,
        dlq: Option<Arc<dyn DeadLetterSink>>,
        dlq_retention: Option<Duration>,
        payload_encryptor: Option<&Arc<PayloadEncryptor>>,
        executor_config: ExecutorConfig,
        state: &Arc<dyn StateStore>,
        clock: &Arc<dyn acteon_time::Clock>,
    ) -> (
        Option<Arc<dyn DeadLetterSink>>,
        acteon_executor::ActionExecutor,
    ) {
        let dlq: Option<Arc<dyn DeadLetterSink>> = if dlq_enabled {
            let raw_dlq = dlq.unwrap_or_else(|| {
                Arc::new(StateDeadLetterSink::new(
                    Arc::clone(state),
                    Arc::clone(clock),
                    dlq_retention,
                ))
            });
            if let Some(enc) = payload_encryptor {
                Some(Arc::new(
                    crate::encrypting_dlq::EncryptingDeadLetterSink::new(raw_dlq, Arc::clone(enc)),
                ))
            } else {
                Some(raw_dlq)
            }
        } else {
            None
        };

        let executor = if let Some(ref dlq_sink) = dlq {
            acteon_executor::ActionExecutor::with_dlq(executor_config, Arc::clone(dlq_sink))
        } else {
            acteon_executor::ActionExecutor::new(executor_config)
        };
        (dlq, executor.clock(Arc::clone(clock)))
    }

    /// Resolve the approval key set from explicit keys, a single secret, or a
    /// freshly generated random 32-byte key.
    fn resolve_approval_keys(
        approval_keys: Option<ApprovalKeySet>,
        approval_secret: Option<Vec<u8>>,
    ) -> ApprovalKeySet {
        if let Some(keys) = approval_keys {
            keys
        } else if let Some(secret) = approval_secret {
            ApprovalKeySet::from_single(secret)
        } else {
            let a = uuid::Uuid::new_v4();
            let b = uuid::Uuid::new_v4();
            let mut secret = Vec::with_capacity(32);
            secret.extend_from_slice(a.as_bytes());
            secret.extend_from_slice(b.as_bytes());
            ApprovalKeySet::from_single(secret)
        }
    }

    /// Validate the sub-chain reference graph and pre-compute step index maps.
    fn build_chain_domain(
        chains: HashMap<String, ChainConfig>,
    ) -> Result<crate::chain_domain::ChainDomain, GatewayError> {
        let chain_graph_errors = acteon_core::validate_chain_graph(&chains);
        if !chain_graph_errors.is_empty() {
            return Err(GatewayError::Configuration(format!(
                "invalid chain graph: {}",
                chain_graph_errors.join("; ")
            )));
        }
        let chain_step_indices: HashMap<String, HashMap<String, usize>> = chains
            .iter()
            .map(|(name, config)| (name.clone(), config.step_index_map()))
            .collect();
        Ok(crate::chain_domain::ChainDomain::new(
            chains,
            chain_step_indices,
        ))
    }

    /// Wrap an optional audit store with compliance decorators (hash chain and
    /// immutability) when configured.
    fn wrap_audit_store(
        audit: Option<Arc<dyn AuditStore>>,
        compliance_config: Option<&acteon_core::ComplianceConfig>,
    ) -> (
        Option<Arc<dyn AuditStore>>,
        Option<Arc<acteon_audit::HashChainAuditStore>>,
    ) {
        let mut hash_chain_store = None;
        let Some(audit_store) = audit else {
            return (None, None);
        };
        let Some(compliance) = compliance_config else {
            return (Some(audit_store), None);
        };
        let store: Arc<dyn AuditStore> = if compliance.hash_chain {
            let hcs = Arc::new(acteon_audit::HashChainAuditStore::new(audit_store));
            hash_chain_store = Some(Arc::clone(&hcs));
            hcs
        } else {
            audit_store
        };
        let store: Arc<dyn AuditStore> = if compliance.immutable_audit {
            Arc::new(acteon_audit::ComplianceAuditStore::new(
                store,
                compliance.clone(),
            ))
        } else {
            store
        };
        (Some(store), hash_chain_store)
    }

    /// Build the gateway's revisioned configuration caches (quotas, templates,
    /// silences, and time intervals).
    fn build_configuration_caches(
        quota_policies: Vec<acteon_core::QuotaPolicy>,
        templates: HashMap<(String, String), HashMap<String, acteon_core::Template>>,
        template_profiles: HashMap<(String, String), HashMap<String, acteon_core::TemplateProfile>>,
        silences: Vec<acteon_core::Silence>,
        time_intervals: Vec<acteon_core::TimeInterval>,
    ) -> Result<crate::sync_state::ConfigurationCaches, GatewayError> {
        let quota_policies = Self::validate_and_group_quota_policies(quota_policies)?;
        Ok(crate::sync_state::ConfigurationCaches {
            quotas: crate::sync_state::QuotaCache::new(quota_policies),
            templates: crate::sync_state::Revisioned::new(
                acteon_state::SyncDomain::Templates,
                crate::sync_state::TemplateCatalog {
                    templates,
                    profiles: template_profiles,
                },
            ),
            silences: crate::sync_state::Revisioned::new(
                acteon_state::SyncDomain::Silences,
                build_silence_cache(silences)?,
            ),
            time_intervals: crate::sync_state::Revisioned::new(
                acteon_state::SyncDomain::TimeIntervals,
                build_time_interval_cache(time_intervals)?,
            ),
        })
    }

    /// Consume the builder and produce a configured [`Gateway`].
    ///
    /// Returns a [`GatewayError::Configuration`] if required fields
    /// (state store, distributed lock) have not been set.
    pub fn build(self) -> Result<Gateway, GatewayError> {
        let state = self
            .state
            .ok_or_else(|| GatewayError::Configuration("state store is required".into()))?;
        let lock = self
            .lock
            .ok_or_else(|| GatewayError::Configuration("distributed lock is required".into()))?;

        let default_timezone = self
            .default_timezone
            .as_deref()
            .map(|tz_name| {
                tz_name.parse::<chrono_tz::Tz>().map_err(|_| {
                    GatewayError::Configuration(format!("invalid default_timezone: {tz_name}"))
                })
            })
            .transpose()?;

        let engine = RuleEngine::new(self.rules);
        let (dlq, executor) = Self::build_dlq_and_executor(
            self.dlq_enabled,
            self.dlq,
            self.dlq_retention,
            self.payload_encryptor.as_ref(),
            self.executor_config,
            &state,
            &self.clock,
        );
        let group_manager = self
            .group_manager
            .unwrap_or_else(|| Arc::new(GroupManager::with_clock(Arc::clone(&self.clock))));
        let approval_keys = Self::resolve_approval_keys(self.approval_keys, self.approval_secret);
        let circuit_breakers = Self::build_circuit_breaker_registry(
            self.circuit_breaker_default,
            &self.circuit_breaker_overrides,
            &self.providers,
            Arc::clone(&state),
            Arc::clone(&lock),
        )?
        .map(|registry| registry.clock(Arc::clone(&self.clock)));
        let configuration = Self::build_configuration_caches(
            self.quota_policies,
            self.templates,
            self.template_profiles,
            self.silences,
            self.time_intervals,
        )?;
        let chain_domain = Self::build_chain_domain(self.chains)?;
        let (stream_tx, _) = tokio::sync::broadcast::channel(self.stream_buffer_size);
        let (audit, hash_chain_store) =
            Self::wrap_audit_store(self.audit, self.compliance_config.as_ref());

        Ok(Gateway {
            workflow_context_store: self.workflow_context_store,
            clock: self.clock,
            state,
            lock,
            engine: Arc::new(crate::rule_configuration::RuleConfiguration::new(engine)),
            providers: self.providers,
            chain_execution: None,
            provider_execution: self.provider_execution.unwrap_or_else(|| {
                Arc::new(acteon_executor::LegacyProviderMediator::new(executor))
            }),
            environment: self.environment,
            metrics: Arc::new(GatewayMetrics::default()),
            audit,
            audit_ttl_seconds: self.audit_ttl_seconds,
            audit_store_payload: self.audit_store_payload,
            audit_tracker: TaskTracker::new(),
            dlq,
            state_machines: self.state_machines,
            group_manager,
            external_url: self.external_url,
            approval_keys,
            llm_evaluator: self.llm_evaluator,
            llm_policy: self.llm_policy,
            llm_policies: self.llm_policies,
            llm_fail_open: self.llm_fail_open,
            chain_domain,
            completed_chain_ttl: self.completed_chain_ttl,
            embedding: self.embedding,
            default_timezone,
            circuit_breakers,
            stream_tx,
            retention: crate::retention_authority::LocalRetention::new(self.retention_policies),
            payload_encryptor: self.payload_encryptor,
            server_signing_key: self.server_signing_key,
            provider_metrics: Arc::new(crate::metrics::ProviderMetrics::default()),
            wasm_runtime: self.wasm_runtime,
            compliance_config: self.compliance_config,
            hash_chain_store,
            enrichments: self.enrichments,
            resource_lookups: self.resource_lookups,
            configuration,
            max_inline_bytes: self.max_inline_bytes,
            max_attachments_per_action: self.max_attachments_per_action,
            queue_poll_cursors: parking_lot::Mutex::new(HashMap::new()),
        })
    }
}

impl Default for GatewayBuilder {
    fn default() -> Self {
        Self::new()
    }
}

/// Compile a list of silences into the gateway cache, keyed by namespace.
///
/// The cache is keyed by namespace alone (not `(namespace, tenant)`) so
/// that hierarchical tenant matching works at dispatch time — a silence
/// on tenant `acme` can cover dispatches to `acme.us-east`. See
/// [`Gateway::check_silence`](crate::Gateway::check_silence) for the
/// match logic.
fn build_silence_cache(
    silences: Vec<acteon_core::Silence>,
) -> Result<HashMap<String, Vec<crate::silence_enforcement::CachedSilence>>, GatewayError> {
    let mut out: HashMap<String, Vec<crate::silence_enforcement::CachedSilence>> = HashMap::new();
    for silence in silences {
        silence.validate().map_err(GatewayError::Configuration)?;
        let cached = crate::silence_enforcement::CachedSilence::new(silence)
            .map_err(GatewayError::Configuration)?;
        let namespace = cached.silence.namespace.clone();
        out.entry(namespace).or_default().push(cached);
    }
    Ok(out)
}

/// Compile a list of time intervals into the gateway cache, keyed by
/// namespace. Mirrors [`build_silence_cache`] so hierarchical tenant
/// matching works at dispatch time.
fn build_time_interval_cache(
    intervals: Vec<acteon_core::TimeInterval>,
) -> Result<HashMap<String, Vec<acteon_core::TimeInterval>>, GatewayError> {
    let mut out: HashMap<String, Vec<acteon_core::TimeInterval>> = HashMap::new();
    for interval in intervals {
        interval.validate().map_err(GatewayError::Configuration)?;
        out.entry(interval.namespace.clone())
            .or_default()
            .push(interval);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use acteon_state_memory::{MemoryDistributedLock, MemoryStateStore};

    /// Minimal mock provider for builder validation tests.
    struct StubProvider(String);
    impl StubProvider {
        fn new(name: &str) -> Self {
            Self(name.into())
        }
    }
    impl acteon_provider::Provider for StubProvider {
        fn name(&self) -> &str {
            &self.0
        }
        async fn execute(
            &self,
            _action: &acteon_core::Action,
        ) -> Result<acteon_core::ProviderResponse, acteon_provider::ProviderError> {
            Ok(acteon_core::ProviderResponse::success(
                serde_json::json!({}),
            ))
        }
        async fn health_check(&self) -> Result<(), acteon_provider::ProviderError> {
            Ok(())
        }
    }

    #[test]
    fn llm_fail_open_default_is_false() {
        // The builder defaults to fail-closed so a deployment that
        // wires an LLM evaluator without explicitly setting
        // fail_open does not silently bypass the guardrail when the
        // evaluator errors. Operators who want fail-open behavior
        // must opt in via .llm_fail_open(true). See issue #120.
        let builder = GatewayBuilder::new();
        assert!(
            !builder.llm_fail_open,
            "GatewayBuilder default for llm_fail_open must remain false (fail-closed)"
        );
    }

    #[test]
    fn build_missing_state_returns_error() {
        let lock = Arc::new(MemoryDistributedLock::new());
        let result = GatewayBuilder::new().lock(lock).build();
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err.to_string().contains("state store is required"));
    }

    #[test]
    fn build_missing_lock_returns_error() {
        let store = Arc::new(MemoryStateStore::new());
        let result = GatewayBuilder::new().state(store).build();
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err.to_string().contains("distributed lock is required"));
    }

    #[test]
    fn build_with_required_fields_succeeds() {
        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());
        let result = GatewayBuilder::new().state(store).lock(lock).build();
        assert!(result.is_ok());
    }

    #[test]
    fn build_rejects_invalid_circuit_breaker_config() {
        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());
        let provider = Arc::new(StubProvider::new("email"));
        let result = GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .provider(provider)
            .circuit_breaker(CircuitBreakerConfig {
                failure_threshold: 0,
                success_threshold: 1,
                recovery_timeout: Duration::from_secs(60),
                fallback_provider: None,
            })
            .build();
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("failure_threshold")
        );
    }

    #[test]
    fn build_rejects_unknown_fallback_provider() {
        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());
        let provider = Arc::new(StubProvider::new("email"));
        let result = GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .provider(provider)
            .circuit_breaker_provider(
                "email",
                CircuitBreakerConfig {
                    fallback_provider: Some("nonexistent".into()),
                    ..CircuitBreakerConfig::default()
                },
            )
            .build();
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("unknown fallback provider")
        );
    }

    #[test]
    fn build_rejects_self_referencing_fallback() {
        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());
        let provider = Arc::new(StubProvider::new("email"));
        let result = GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .provider(provider)
            .circuit_breaker_provider(
                "email",
                CircuitBreakerConfig {
                    fallback_provider: Some("email".into()),
                    ..CircuitBreakerConfig::default()
                },
            )
            .build();
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("self-referencing fallback")
        );
    }

    #[test]
    fn build_rejects_fallback_cycle() {
        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());
        let result = GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .provider(Arc::new(StubProvider::new("a")))
            .provider(Arc::new(StubProvider::new("b")))
            .provider(Arc::new(StubProvider::new("c")))
            .circuit_breaker_provider(
                "a",
                CircuitBreakerConfig {
                    fallback_provider: Some("b".into()),
                    ..CircuitBreakerConfig::default()
                },
            )
            .circuit_breaker_provider(
                "b",
                CircuitBreakerConfig {
                    fallback_provider: Some("c".into()),
                    ..CircuitBreakerConfig::default()
                },
            )
            .circuit_breaker_provider(
                "c",
                CircuitBreakerConfig {
                    fallback_provider: Some("a".into()),
                    ..CircuitBreakerConfig::default()
                },
            )
            .build();
        assert!(result.is_err());
        assert!(
            result.unwrap_err().to_string().contains("cycle"),
            "should detect A→B→C→A cycle"
        );
    }

    #[test]
    fn build_rejects_quota_policy_zero_max_actions() {
        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());
        let policy = acteon_core::QuotaPolicy {
            id: "q-bad".into(),
            namespace: "ns".into(),
            tenant: "t".into(),
            provider: None,
            principal: None,
            per_principal: false,
            max_actions: 0,
            window: acteon_core::quota::QuotaWindow::Daily,
            overage_behavior: acteon_core::quota::OverageBehavior::Block,
            enabled: true,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            description: None,
            labels: HashMap::new(),
        };
        let result = GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .quota_policy(policy)
            .build();
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("max_actions must be greater than 0"),
            "should reject quota with zero max_actions"
        );
    }

    #[test]
    fn build_rejects_quota_policy_zero_window() {
        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());
        let policy = acteon_core::QuotaPolicy {
            id: "q-bad2".into(),
            namespace: "ns".into(),
            tenant: "t".into(),
            provider: None,
            principal: None,
            per_principal: false,
            max_actions: 100,
            window: acteon_core::quota::QuotaWindow::Custom { seconds: 0 },
            overage_behavior: acteon_core::quota::OverageBehavior::Block,
            enabled: true,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            description: None,
            labels: HashMap::new(),
        };
        let result = GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .quota_policy(policy)
            .build();
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("quota window duration must be greater than 0"),
            "should reject quota with zero-duration window"
        );
    }

    #[test]
    fn build_accepts_valid_fallback_chain() {
        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());
        let result = GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .provider(Arc::new(StubProvider::new("a")))
            .provider(Arc::new(StubProvider::new("b")))
            .provider(Arc::new(StubProvider::new("c")))
            .circuit_breaker_provider(
                "a",
                CircuitBreakerConfig {
                    fallback_provider: Some("b".into()),
                    ..CircuitBreakerConfig::default()
                },
            )
            .circuit_breaker_provider(
                "b",
                CircuitBreakerConfig {
                    fallback_provider: Some("c".into()),
                    ..CircuitBreakerConfig::default()
                },
            )
            .build();
        assert!(result.is_ok(), "A→B→C (no cycle) should be accepted");
    }

    #[test]
    fn builder_wasm_runtime() {
        use acteon_wasm_runtime::MockWasmRuntime;

        let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());
        let wasm = Arc::new(MockWasmRuntime::new(true));

        let gateway = GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .wasm_runtime(wasm)
            .build()
            .unwrap();

        assert!(gateway.wasm_runtime().is_some());
    }

    #[test]
    fn builder_without_wasm_runtime() {
        let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());

        let gateway = GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .build()
            .unwrap();

        assert!(gateway.wasm_runtime().is_none());
    }
}
