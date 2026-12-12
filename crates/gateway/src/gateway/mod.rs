mod approvals;
mod chains;
pub(crate) use chains::AdvanceStepCtx;
mod dispatch;
mod execution;
mod playground;
mod verdicts;

#[cfg(test)]
mod tests;

pub use approvals::{ApprovalKey, ApprovalKeySet, ApprovalRecord, ApprovalStatus};

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use tokio_util::task::TaskTracker;
use tracing::{info, warn};

use acteon_audit::AuditRecord;
use acteon_audit::store::AuditStore;
use acteon_core::{Action, Caller, ChainConfig, ChainState, StateMachineConfig, StreamEvent};
use acteon_executor::{DeadLetterEntry, DeadLetterSink, ProviderExecutionMediator};
use acteon_provider::ProviderRegistry;
use acteon_rules::{RuleEngine, RuleVerdict};
use acteon_state::{DistributedLock, KeyKind, StateKey, StateStore};

use crate::audit_helpers::build_intent_audit_record;
use crate::error::GatewayError;
use crate::group_manager::GroupManager;
use crate::metrics::GatewayMetrics;
use crate::task_engine::TaskEngine;

/// Trusted dispatch origin selected by server-side entry points, never payload fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DispatchOrigin {
    External,
    Chain,
    Precounted,
    Scheduled,
}

enum ProviderDispatchCondition {
    Dedup {
        key: StateKey,
        ttl: Option<Duration>,
    },
    Throttle {
        key: StateKey,
        max_count: u64,
        window_seconds: u64,
    },
}

/// Holds the per-dispatch distributed lock and guarantees it is released on
/// every exit path of the dispatch pipeline.
///
/// The pipeline's explicit release sites `take()` the inner guard and `await`
/// the release, so the common paths stay synchronous and surface lock errors.
/// Any *other* early return — a rule-evaluation error, an enrichment or
/// template-render failure, a `?` anywhere in the locked section — drops this
/// wrapper, whose `Drop` spawns the async release. Without it, an error path
/// would drop the raw guard without releasing, leaving the lock held for its
/// full 30s TTL and blocking every retry that reuses the same (client-settable)
/// `action.id` until the TTL lapses.
struct DispatchLockGuard(Option<Box<dyn acteon_state::LockGuard>>);

impl DispatchLockGuard {
    /// Take the inner guard so the caller can `await` an explicit release.
    /// Leaves the wrapper empty, so its `Drop` becomes a no-op.
    fn take(&mut self) -> Option<Box<dyn acteon_state::LockGuard>> {
        self.0.take()
    }
}

impl Drop for DispatchLockGuard {
    fn drop(&mut self) {
        if let Some(guard) = self.0.take() {
            // Release is async; the explicit pipeline paths awaited it, so this
            // only runs for early-return/error paths. Spawn it (best-effort) so
            // the lock frees immediately instead of waiting out its TTL. If no
            // runtime is current (e.g. dropped during shutdown), fall back to
            // TTL expiry.
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    let _ = guard.release().await;
                });
            }
        }
    }
}

/// Cache map for pinned chain definitions, keyed by
/// namespace + tenant + chain name + version.
pub(crate) type PinnedConfigCache = HashMap<(String, String, String, u64), Arc<ChainConfig>>;

/// The central gateway that orchestrates the action dispatch pipeline.
///
/// The dispatch pipeline for each action:
/// 1. Acquire a distributed lock scoped to the action.
/// 2. Evaluate all rules to produce a [`RuleVerdict`].
/// 3. Execute the verdict (allow, deduplicate, suppress, reroute, throttle, etc.).
/// 4. Release the lock and return the [`acteon_core::ActionOutcome`].
pub struct Gateway {
    pub(crate) workflow_context_store: Option<Arc<acteon_governance::context::TrustedContextStore>>,
    pub(crate) clock: Arc<dyn acteon_time::Clock>,
    // Note: manual `Debug` impl below because trait objects lack `Debug`.
    pub(crate) state: Arc<dyn StateStore>,
    pub(crate) lock: Arc<dyn DistributedLock>,
    pub(crate) engine: Arc<crate::rule_configuration::RuleConfiguration>,
    pub(crate) providers: ProviderRegistry,
    pub(crate) provider_execution: Arc<dyn ProviderExecutionMediator>,
    pub(crate) chain_execution:
        Option<Arc<dyn acteon_executor::plan::engine::ChainExecutionMediator>>,
    pub(crate) environment: HashMap<String, String>,
    pub(crate) metrics: Arc<GatewayMetrics>,
    pub(crate) audit: Option<Arc<dyn AuditStore>>,
    pub(crate) audit_ttl_seconds: Option<u64>,
    pub(crate) audit_store_payload: bool,
    pub(crate) audit_tracker: TaskTracker,
    pub(crate) dlq: Option<Arc<dyn DeadLetterSink>>,
    pub(crate) state_machines: HashMap<String, StateMachineConfig>,
    pub(crate) group_manager: Arc<GroupManager>,
    pub(crate) external_url: Option<String>,
    pub(crate) approval_keys: ApprovalKeySet,
    pub(crate) llm_evaluator: Option<Arc<dyn acteon_llm::LlmEvaluator>>,
    pub(crate) llm_policy: String,
    pub(crate) llm_policies: HashMap<String, String>,
    pub(crate) llm_fail_open: bool,
    /// Owns mutable chain configuration, step indexes, and pinned definitions.
    pub(crate) chain_domain: crate::chain_domain::ChainDomain,
    pub(crate) completed_chain_ttl: Option<Duration>,
    pub(crate) embedding: Option<Arc<dyn acteon_rules::EmbeddingEvalSupport>>,
    pub(crate) default_timezone: Option<chrono_tz::Tz>,
    pub(crate) circuit_breakers: Option<crate::circuit_breaker::CircuitBreakerRegistry>,
    /// Broadcast channel for real-time SSE event streaming.
    pub(crate) stream_tx: tokio::sync::broadcast::Sender<StreamEvent>,
    /// Optional payload encryptor for encrypting action payloads at rest.
    pub(crate) payload_encryptor: Option<Arc<acteon_crypto::PayloadEncryptor>>,
    /// Optional signing key for server-originated actions (chains, recurring, DLQ replays).
    pub(crate) server_signing_key: Option<Arc<acteon_crypto::signing::ActionSigningKey>>,
    /// Explicit embedded policy ownership; persisted policies are read live.
    pub(crate) retention: crate::retention_authority::LocalRetention,
    /// Revisioned configuration; templates and profiles share one snapshot.
    pub(crate) configuration: crate::sync_state::ConfigurationCaches,
    /// Per-provider execution metrics (latency, success/failure counters).
    pub(crate) provider_metrics: Arc<crate::metrics::ProviderMetrics>,
    /// Optional WASM plugin runtime for rule condition evaluation.
    pub(crate) wasm_runtime: Option<Arc<dyn acteon_wasm_runtime::WasmPluginRuntime>>,
    /// Optional compliance configuration for `SOC2`/`HIPAA` audit mode.
    pub(crate) compliance_config: Option<acteon_core::ComplianceConfig>,
    /// Typed reference to the hash chain audit store for chain verification.
    pub(crate) hash_chain_store: Option<Arc<acteon_audit::HashChainAuditStore>>,
    /// Pre-dispatch enrichment configurations.
    pub(crate) enrichments: Vec<acteon_core::EnrichmentConfig>,
    /// Resource lookup providers for enrichment (keyed by provider name).
    pub(crate) resource_lookups: HashMap<String, Arc<dyn acteon_provider::ResourceLookup>>,
    /// Maximum allowed size for a single attachment after `base64` decoding (bytes).
    pub(crate) max_inline_bytes: u64,
    /// Maximum number of attachments per action.
    pub(crate) max_attachments_per_action: usize,
    /// Per-(namespace, tenant, queue) rotating cursor for bounded worker polling.
    pub(crate) queue_poll_cursors: parking_lot::Mutex<HashMap<(String, String, String), String>>,
}

/// One bounded page returned by a gateway discovery method.
#[derive(Debug, Clone)]
pub struct GatewayListPage<T> {
    /// Decoded entries matching the query filter in this page.
    pub entries: Vec<T>,
    /// Opaque continuation cursor for the next page, if more candidates may exist.
    pub next_cursor: Option<String>,
    /// Number of backend candidate rows examined in this request.
    pub examined: usize,
    /// Whether the backend is advancing an index migration.
    pub index_migration: bool,
}

impl std::fmt::Debug for Gateway {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gateway")
            .field("environment", &self.environment)
            .field("metrics", &self.metrics)
            .finish_non_exhaustive()
    }
}

impl Gateway {
    /// Trusted startup boundary. Install before exposing the gateway to callers.
    /// This replaces execution entirely, with no legacy fallback on refusal.
    pub fn install_provider_execution_mediator(
        &mut self,
        mediator: Arc<dyn ProviderExecutionMediator>,
    ) {
        self.provider_execution = mediator;
    }
    /// Install the trusted durable chain boundary before exposing this gateway.
    pub fn install_chain_execution_mediator(
        &mut self,
        mediator: Arc<dyn acteon_executor::plan::engine::ChainExecutionMediator>,
    ) {
        self.chain_execution = Some(mediator);
    }
    /// Returns the WASM plugin runtime, if configured.
    pub fn wasm_runtime(&self) -> Option<&dyn acteon_wasm_runtime::WasmPluginRuntime> {
        self.wasm_runtime.as_deref()
    }

    /// Resolve all attachments on an action into [`ResolvedAttachment`](acteon_core::ResolvedAttachment) instances.
    ///
    /// Decodes each attachment's `base64` data and validates size limits.
    ///
    /// Returns an error if:
    /// - The action has more attachments than `max_attachments_per_action`.
    /// - An attachment exceeds `max_inline_bytes` after decoding.
    /// - `Base64` decoding fails.
    pub fn resolve_attachments(
        &self,
        action: &Action,
    ) -> Result<Vec<acteon_core::ResolvedAttachment>, GatewayError> {
        use base64::Engine;

        if action.attachments.is_empty() {
            return Ok(Vec::new());
        }

        if action.attachments.len() > self.max_attachments_per_action {
            return Err(GatewayError::Attachment(format!(
                "action has {} attachments, max is {}",
                action.attachments.len(),
                self.max_attachments_per_action
            )));
        }

        let mut resolved = Vec::with_capacity(action.attachments.len());

        for attachment in &action.attachments {
            let data = base64::engine::general_purpose::STANDARD
                .decode(&attachment.data_base64)
                .map_err(|e| {
                    GatewayError::Attachment(format!(
                        "failed to decode base64 for '{}': {e}",
                        attachment.filename
                    ))
                })?;

            let size = data.len() as u64;
            if size > self.max_inline_bytes {
                return Err(GatewayError::Attachment(format!(
                    "attachment '{}' is {size} bytes, max is {}",
                    attachment.filename, self.max_inline_bytes
                )));
            }

            resolved.push(acteon_core::ResolvedAttachment {
                id: attachment.id.clone(),
                name: attachment.name.clone(),
                filename: attachment.filename.clone(),
                content_type: attachment.content_type.clone(),
                data,
            });
        }

        Ok(resolved)
    }

    /// Returns the compliance configuration, if set.
    pub fn compliance_config(&self) -> Option<&acteon_core::ComplianceConfig> {
        self.compliance_config.as_ref()
    }

    /// Verify the integrity of the audit hash chain for a `(namespace, tenant)` pair.
    ///
    /// Returns `None` if hash chaining is not enabled.
    pub async fn verify_audit_chain(
        &self,
        namespace: &str,
        tenant: &str,
        from: Option<chrono::DateTime<Utc>>,
        to: Option<chrono::DateTime<Utc>>,
    ) -> Result<Option<acteon_core::HashChainVerification>, GatewayError> {
        match &self.hash_chain_store {
            Some(store) => {
                let result = store
                    .verify_chain(namespace, tenant, from, to)
                    .await
                    .map_err(|e| {
                        GatewayError::Configuration(format!("chain verification failed: {e}"))
                    })?;
                Ok(Some(result))
            }
            None => Ok(None),
        }
    }

    /// Returns a reference to the payload encryptor, if configured.
    pub fn payload_encryptor(&self) -> Option<&acteon_crypto::PayloadEncryptor> {
        self.payload_encryptor.as_deref()
    }

    /// Record an audit entry, either synchronously (blocking the pipeline) or
    /// asynchronously (fire-and-forget), depending on the compliance configuration.
    ///
    /// When `sync_audit_writes` is enabled, the caller awaits the write inline
    /// so the audit record is guaranteed to be persisted before the dispatch
    /// pipeline returns.
    /// Whether compliance mode requires synchronous, durable audit writes
    /// (SOC2/HIPAA `sync_audit_writes`). When true, the dispatch pipeline
    /// writes a pre-execution intent record and fails closed if it cannot be
    /// persisted, so an action that can't be recorded is never executed.
    fn sync_audit_writes(&self) -> bool {
        self.compliance_config
            .as_ref()
            .is_some_and(|c| c.sync_audit_writes)
    }

    async fn emit_audit_record(&self, audit: &Arc<dyn AuditStore>, record: AuditRecord) {
        if self.sync_audit_writes() {
            if let Err(e) = audit.record(record).await {
                warn!(error = %e, "audit recording failed (sync)");
            }
        } else {
            let audit = Arc::clone(audit);
            self.audit_tracker.spawn(async move {
                if let Err(e) = audit.record(record).await {
                    warn!(error = %e, "audit recording failed");
                }
            });
        }
    }

    /// Compliance: in `sync_audit_writes` mode, durably record the INTENT to
    /// execute `action` *before* any provider side effect, returning
    /// [`GatewayError::AuditWriteFailed`] if it cannot be persisted so the
    /// caller can fail closed. A no-op outside compliance mode (or when no
    /// audit store is configured).
    ///
    /// This gives the chain step and parallel sub-step paths the same
    /// pre-execution guarantee as single dispatch (step 3f): an action that
    /// cannot be recorded never runs, so there is no unaudited side effect.
    /// Intent records carry the `pending` outcome and are excluded from
    /// analytics, so duplicates across retries are harmless.
    async fn write_step_intent(
        &self,
        action: &Action,
        chain_id: &str,
        caller: Option<&Caller>,
    ) -> Result<(), GatewayError> {
        if self.sync_audit_writes()
            && let Some(ref audit) = self.audit
        {
            let mut intent = build_intent_audit_record(
                format!("{}-intent", uuid::Uuid::now_v7()),
                action,
                &RuleVerdict::Allow(None),
                self.clock.now(),
                self.effective_audit_ttl(&action.namespace, &action.tenant)
                    .await,
                self.audit_store_payload,
                caller,
            );
            // Correlate the intent back to its chain (the shared builder, used
            // by single dispatch too, leaves `chain_id` unset).
            intent.chain_id = Some(chain_id.to_owned());
            if let Err(e) = audit.record(intent).await {
                return Err(GatewayError::AuditWriteFailed(e.to_string()));
            }
        }
        Ok(())
    }

    /// Encrypt a state value if a payload encryptor is configured, otherwise passthrough.
    pub fn encrypt_state_value(&self, value: &str) -> Result<String, GatewayError> {
        match self.payload_encryptor {
            Some(ref enc) => enc.encrypt_str(value).map_err(|e| {
                GatewayError::Configuration(format!("payload encryption failed: {e}"))
            }),
            None => Ok(value.to_owned()),
        }
    }

    /// Decrypt a state value if a payload encryptor is configured, otherwise passthrough.
    pub fn decrypt_state_value(&self, value: &str) -> Result<String, GatewayError> {
        match self.payload_encryptor {
            Some(ref enc) => enc.decrypt_str(value).map_err(|e| {
                GatewayError::Configuration(format!("payload decryption failed: {e}"))
            }),
            None => Ok(value.to_owned()),
        }
    }

    /// Return a reference to the gateway metrics.
    pub fn metrics(&self) -> &GatewayMetrics {
        &self.metrics
    }

    /// Sign a server-originated action with the configured server signing key.
    ///
    /// Does nothing when no server signing key is configured or when the action
    /// already carries a signature.
    pub fn sign_server_action(&self, action: &mut Action) {
        if action.signature.is_some() {
            return;
        }
        if let Some(ref key) = self.server_signing_key {
            let canonical = action.canonical_bytes();
            action.signature = Some(key.sign(&canonical));
            action.signer_id = Some(key.signer_id().to_owned());
        }
    }

    /// Return a shared reference to the gateway's metrics.
    pub fn metrics_arc(&self) -> Arc<GatewayMetrics> {
        Arc::clone(&self.metrics)
    }

    /// Return a reference to the circuit breaker registry, if configured.
    pub fn circuit_breakers(&self) -> Option<&crate::circuit_breaker::CircuitBreakerRegistry> {
        self.circuit_breakers.as_ref()
    }

    /// Return a reference to the per-provider execution metrics.
    pub fn provider_metrics(&self) -> &crate::metrics::ProviderMetrics {
        &self.provider_metrics
    }

    /// Return the list of registered provider names.
    pub fn provider_names(&self) -> Vec<&str> {
        self.providers.list()
    }

    /// Return bounded health checks, cached for ten seconds across callers.
    pub async fn check_provider_health(&self) -> Vec<acteon_provider::health::HealthStatus> {
        acteon_provider::health::check_all(&self.providers).await
    }

    /// Replace the rule engine's rules with a new set, re-sorting by priority.
    pub fn reload_rules(&self, rules: Vec<acteon_rules::Rule>) {
        self.engine.replace(rules);
    }

    /// Return an owned copy of the sorted rules. Use `rule_snapshot` to retain a
    /// consistent engine without copying its rules.
    pub fn rules(&self) -> Vec<acteon_rules::Rule> {
        self.rule_snapshot().rules().to_vec()
    }

    /// Capture immutable rules without retaining a configuration lock.
    pub fn rule_snapshot(&self) -> Arc<RuleEngine> {
        self.engine.snapshot()
    }

    /// Return the registered chain configurations.
    pub fn chain_configs(&self) -> Vec<ChainConfig> {
        self.chain_domain.list()
    }

    /// Return a single chain config by name.
    pub fn chain_config(&self, name: &str) -> Option<ChainConfig> {
        self.chain_domain.get(name)
    }

    /// Add or replace a chain definition. Validates the config and the full graph
    /// (cycles, dangling refs) before committing. Returns validation errors if invalid.
    ///
    /// Replacing an existing definition bumps its version (`max(existing + 1,
    /// supplied)`). In-flight executions are unaffected: they advance against
    /// the definition snapshot pinned when they started.
    pub fn set_chain_config(&self, config: ChainConfig) -> Result<(), Vec<String>> {
        self.chain_domain.set(config)
    }

    /// Remove a chain definition by name. Returns the removed config, or
    /// `Ok(None)` when no such definition exists. Fails when another
    /// definition still references it as a sub-chain, so deletions cannot
    /// leave dangling references for in-flight or future executions.
    pub fn remove_chain_config(&self, name: &str) -> Result<Option<ChainConfig>, Vec<String>> {
        self.chain_domain.remove(name)
    }

    /// Enable a rule by name. Returns `true` if the rule was found.
    pub fn enable_rule(&self, name: &str) -> bool {
        self.engine.set_enabled(name, true)
    }

    /// Disable a rule by name. Returns `true` if the rule was found.
    pub fn disable_rule(&self, name: &str) -> bool {
        self.engine.set_enabled(name, false)
    }

    /// Gracefully shut down the gateway, waiting for all pending audit tasks.
    ///
    /// This method closes the audit task tracker (preventing new tasks from
    /// being spawned) and waits for all in-flight audit recording tasks to
    /// complete. Call this during server shutdown to avoid losing audit data.
    pub async fn shutdown(&self) {
        self.audit_tracker.close();
        self.audit_tracker.wait().await;
        info!("gateway shutdown complete");
    }

    /// Access the configured sink for scoped, recoverable dead-letter operations.
    /// Embedded callers are responsible for deriving selections from trusted
    /// authorization. The HTTP API supplies the authenticated context and grants.
    pub fn dlq_sink(&self) -> Option<Arc<dyn DeadLetterSink>> {
        self.dlq.clone()
    }

    /// Return the number of entries in the dead-letter queue.
    ///
    /// Returns `None` if the DLQ is not enabled.
    pub async fn dlq_len(&self) -> Option<usize> {
        if let Some(ref dlq) = self.dlq {
            Some(dlq.len().await)
        } else {
            None
        }
    }

    /// Return `true` if the dead-letter queue is empty or not enabled.
    pub async fn dlq_is_empty(&self) -> bool {
        if let Some(ref dlq) = self.dlq {
            dlq.is_empty().await
        } else {
            true
        }
    }

    /// Legacy destructive extraction for custom sinks.
    ///
    /// The default state-backed sink refuses extraction and retains entries.
    /// Use recovery operations through `dlq_sink` instead. Disabled queues return empty.
    pub async fn dlq_drain(&self) -> Vec<DeadLetterEntry> {
        if let Some(ref dlq) = self.dlq {
            dlq.drain().await
        } else {
            Vec::new()
        }
    }

    /// Count only entries permitted by a credential's exact context and grants.
    pub async fn dlq_len_selected(
        &self,
        selection: &acteon_executor::DeadLetterSelection,
    ) -> Option<usize> {
        match &self.dlq {
            Some(dlq) => Some(dlq.len_selected(selection).await),
            None => None,
        }
    }

    /// Legacy scoped extraction for custom sinks. The default state-backed sink
    /// refuses destructive extraction; use recovery operations through `dlq_sink`.
    pub async fn dlq_drain_selected(
        &self,
        selection: &acteon_executor::DeadLetterSelection,
    ) -> Vec<DeadLetterEntry> {
        match &self.dlq {
            Some(dlq) => dlq.drain_selected(selection).await,
            None => Vec::new(),
        }
    }

    /// Remove expired entries from a DLQ that has a local retention policy.
    ///
    /// Returns `None` when the DLQ is disabled. Custom sinks may return zero
    /// when retention is enforced by their durable backend instead.
    pub async fn dlq_cleanup_expired(&self) -> Option<usize> {
        if let Some(dlq) = &self.dlq {
            Some(dlq.cleanup_expired().await)
        } else {
            None
        }
    }

    /// Cumulative failed dead-letter storage/cryptographic operations.
    pub fn dlq_failure_count(&self) -> u64 {
        self.dlq.as_ref().map_or(0, |sink| sink.failure_count())
    }

    /// Return `true` if the dead-letter queue is enabled.
    pub fn dlq_enabled(&self) -> bool {
        self.dlq.is_some()
    }

    /// Return a flat snapshot of all in-memory quota policies.
    ///
    /// Since Phase 3, a single `(namespace, tenant)` pair may hold
    /// multiple policies (one generic + several provider-scoped), so
    /// this returns every policy across every bucket.
    pub fn quota_policies(&self) -> Vec<acteon_core::QuotaPolicy> {
        self.configuration.quotas.all()
    }

    /// Add or replace a quota policy. Policies are bucketed by
    /// `"namespace:tenant"`; within a bucket, existing entries with
    /// the same `id` are replaced in place while new `id`s are
    /// appended, allowing generic and per-provider policies to
    /// coexist for the same tenant.
    /// These in-process definitions do not expire or disappear on distributed
    /// cache invalidation. They override persisted records with the same ID
    /// and immutable scope; other persisted policies remain enforced. Invalid
    /// combinations fail closed during dispatch.
    pub fn set_quota_policy(&self, policy: acteon_core::QuotaPolicy) {
        self.configuration.quotas.set(policy);
    }

    /// Invalidate a scope after a durable mutation, including any cold reads
    /// already in flight. The next dispatch reloads the complete policy bucket.
    pub fn invalidate_quota_scope(&self, namespace: &str, tenant: &str) {
        self.configuration.quotas.invalidate(namespace, tenant);
    }

    /// Invalidate all buckets under one publication generation after an atomic
    /// static configuration replacement. In-flight reads cannot reinstall them.
    /// Explicit in-process policy definitions remain configured.
    pub fn invalidate_quota_cache(&self) {
        self.configuration.quotas.invalidate_all();
    }

    /// Remove a single quota policy from its `(namespace, tenant)`
    /// bucket by its `id`. Returns the removed policy if it existed.
    /// Removes its local definition and invalidates the distributed observation
    /// of this bucket. Persisted records are not deleted and may reappear on
    /// the next durable lookup.
    pub fn remove_quota_policy_by_id(
        &self,
        namespace: &str,
        tenant: &str,
        id: &str,
    ) -> Option<acteon_core::QuotaPolicy> {
        self.configuration.quotas.remove(namespace, tenant, id)
    }

    /// Load a complete replacement rule set from a directory.
    ///
    /// Read or parse failures leave the current engine unchanged. A successful
    /// load with no matching rules intentionally installs an empty rule set.
    pub fn load_rules_from_directory(
        &self,
        path: &std::path::Path,
        frontends: &[&dyn acteon_rules::RuleFrontend],
    ) -> Result<usize, GatewayError> {
        self.engine.load_sync(path, frontends)
    }

    /// Parse on the blocking pool and publish only if no newer successful rule
    /// update has already been installed. Parse failures retain active policy.
    pub async fn load_rules_from_directory_async(
        &self,
        path: std::path::PathBuf,
        frontends: Vec<Arc<dyn acteon_rules::RuleFrontend>>,
    ) -> Result<usize, GatewayError> {
        self.engine.load_owned(path, frontends).await
    }

    /// Bounded cross-scope scan helper for foreground configuration cache
    /// refreshes. Uses `scan_keys_by_kind_page_bounded` with a 2-second
    /// deadline and bounded page budget so a foreground mutation never triggers
    /// an unbounded full-store scan; oversized catalogs fail closed and defer
    /// to background reconciliation.
    pub(crate) async fn scan_kind_bounded_for_refresh(
        &self,
        kind: KeyKind,
    ) -> Result<Vec<(String, String)>, GatewayError> {
        const MAX_DATA_PAGES: usize = 25;
        const MAX_MIGRATION_HOPS: usize = 256;
        const PAGE_SIZE: usize = 100;
        let deadline = Duration::from_secs(2);
        let started = tokio::time::Instant::now();
        let mut rows = Vec::new();
        let mut cursor: Option<String> = None;
        let mut data_pages = 0usize;
        let mut migration_hops = 0usize;

        while data_pages < MAX_DATA_PAGES && migration_hops < MAX_MIGRATION_HOPS {
            let remaining = deadline
                .checked_sub(started.elapsed())
                .ok_or(GatewayError::State(acteon_state::StateError::Timeout(
                    deadline,
                )))?;
            let page = tokio::time::timeout(
                remaining,
                self.state.scan_keys_by_kind_page_bounded(
                    kind.clone(),
                    cursor.as_deref(),
                    PAGE_SIZE,
                ),
            )
            .await
            .map_err(|_| GatewayError::State(acteon_state::StateError::Timeout(deadline)))??;
            if page.entries.is_empty() && page.index_migration {
                migration_hops += 1;
            } else {
                data_pages += 1;
                rows.extend(page.entries);
            }
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => return Ok(rows),
            }
        }

        Err(GatewayError::State(acteon_state::StateError::Backend(
            "foreground configuration refresh exceeded bounded candidate budget".into(),
        )))
    }

    /// Register a state machine configuration.
    pub fn register_state_machine(&mut self, config: StateMachineConfig) {
        self.state_machines.insert(config.name.clone(), config);
    }

    /// Get the shared group manager.
    ///
    /// Returns a clone of the `Arc` to allow sharing with a
    /// [`BackgroundProcessor`](crate::background::BackgroundProcessor).
    pub fn group_manager(&self) -> Arc<GroupManager> {
        Arc::clone(&self.group_manager)
    }

    /// Get a reference to the state store.
    pub fn state_store(&self) -> &Arc<dyn StateStore> {
        &self.state
    }

    /// Get a clone of the audit store, if one is configured.
    ///
    /// This is the compliance-decorated store (hash chain / immutable
    /// audit applied as configured), so callers that record their own
    /// audit entries — e.g. the [`BackgroundProcessor`](crate::background::BackgroundProcessor)
    /// stale-task reaper — share the same tamper-evident chain as
    /// action records.
    pub fn audit_store(&self) -> Option<Arc<dyn AuditStore>> {
        self.audit.clone()
    }

    /// Best-effort A2A bridge hook: if the named chain has a linked
    /// A2A Task (`ChainState.task_id`), project the chain's current
    /// status onto the task's state via the
    /// [`task_chain_bridge`](crate::task_chain_bridge). Logged on
    /// failure but never propagated — the chain row is authoritative
    /// and a projection hiccup must not unwind the chain mutation
    /// that just succeeded.
    pub(crate) async fn project_chain_to_task(&self, chain: &ChainState) -> bool {
        match self.project_chain_to_task_checked(chain).await {
            Ok(projected) => projected,
            Err(error) => {
                warn!(chain_id = %chain.chain_id, task_id = ?chain.task_id, %error,
                    "bridge: chain → task projection failed");
                false
            }
        }
    }

    /// Recovery must distinguish a failed projection from an unchanged one before
    /// acknowledging its durable repair hint. Foreground writes remain best effort.
    pub(crate) async fn project_chain_to_task_checked(
        &self,
        chain: &ChainState,
    ) -> Result<bool, GatewayError> {
        if chain.task_id.is_none() {
            return Ok(false);
        }
        let engine = match &self.audit {
            Some(audit) => TaskEngine::new(self.state.clone())
                .with_clock(self.clock.clone())
                .with_audit(audit.clone()),
            None => TaskEngine::new(self.state.clone()).with_clock(self.clock.clone()),
        };
        crate::task_chain_bridge::project_chain_to_linked_task(&engine, chain)
            .await
            .map_err(|error| GatewayError::ChainError(error.to_string()))
    }

    /// Shared clock used by gateway decisions and execution timers.
    pub fn clock(&self) -> Arc<dyn acteon_time::Clock> {
        Arc::clone(&self.clock)
    }

    /// Get a clone of the broadcast sender for SSE event streaming.
    ///
    /// Callers can use `subscribe()` on the returned sender to create
    /// new receivers, or hold the sender to emit additional events.
    pub fn stream_tx(&self) -> &tokio::sync::broadcast::Sender<StreamEvent> {
        &self.stream_tx
    }

    /// Emit a stream event on the broadcast channel (fire-and-forget).
    ///
    /// No-op if there are no subscribers. Does not propagate send errors.
    fn emit_stream_event(&self, event: StreamEvent) {
        let _ = self.stream_tx.send(event);
    }
}
