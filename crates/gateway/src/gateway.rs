use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use tokio_util::task::TaskTracker;
use tracing::{debug, error, info, instrument, warn};

use acteon_audit::AuditRecord;
use acteon_audit::store::AuditStore;
use acteon_core::chain::WaitState;
use acteon_core::{
    Action, ActionError, ActionId, ActionOutcome, Caller, ChainConfig, ChainState, ChainStatus,
    ChainStepConfig, ExecutionEventType, ProviderResponse, StateMachineConfig, StepKind,
    StepResult, StreamEvent, StreamEventType, compute_fingerprint, outcome_category,
    sanitize_outcome,
};
use acteon_executor::{
    DeadLetterEntry, DeadLetterSink, ProviderExecutionAdmission, ProviderExecutionMediator,
    ProviderInvocation, ProviderInvocationOrigin,
};
use acteon_provider::ProviderRegistry;
use acteon_rules::{EvalContext, RuleEngine, RuleVerdict};
use acteon_state::{DistributedLock, KeyKind, StateKey, StateStore};

use crate::task_engine::TaskEngine;

use serde::{Deserialize, Serialize};

use crate::circuit_breaker::CircuitBreakerRegistry;
use crate::group_manager::GroupManager;

use crate::error::GatewayError;
use crate::metrics::GatewayMetrics;

type HmacSha256 = Hmac<Sha256>;

/// A named HMAC key for signing/verifying approval URLs.
#[derive(Debug, Clone)]
pub struct ApprovalKey {
    /// Key identifier included in signed URLs.
    pub kid: String,
    /// The raw HMAC secret bytes.
    pub secret: Vec<u8>,
}

/// Ordered set of HMAC keys. Index 0 = current signing key.
#[derive(Debug, Clone)]
pub struct ApprovalKeySet {
    keys: Vec<ApprovalKey>,
}

impl ApprovalKeySet {
    /// Create a new key set. Panics if `keys` is empty.
    pub fn new(keys: Vec<ApprovalKey>) -> Self {
        assert!(
            !keys.is_empty(),
            "ApprovalKeySet must have at least one key"
        );
        Self { keys }
    }

    /// Create a key set from a single secret (legacy compatibility). Uses kid `"k0"`.
    pub fn from_single(secret: Vec<u8>) -> Self {
        Self {
            keys: vec![ApprovalKey {
                kid: "k0".into(),
                secret,
            }],
        }
    }

    /// The current signing key (first in the list).
    pub fn current(&self) -> &ApprovalKey {
        &self.keys[0]
    }

    /// Look up a key by its kid.
    pub fn get(&self, kid: &str) -> Option<&ApprovalKey> {
        self.keys.iter().find(|k| k.kid == kid)
    }

    /// All keys (for try-all verification).
    pub fn all(&self) -> &[ApprovalKey] {
        &self.keys
    }
}

// Signed URLs have whole-second precision. Round up so a link does not
// expire before the precise record deadline; decision paths also check the
// record itself, so rounding cannot extend approval authority.
fn approval_signature_expiry(expires_at: chrono::DateTime<Utc>) -> i64 {
    expires_at.timestamp() + i64::from(expires_at.timestamp_subsec_nanos() != 0)
}

/// A stored approval record awaiting human decision.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalRecord {
    /// The original action to execute on approval.
    pub action: Action,
    /// The approval ID (UUID).
    pub token: String,
    /// Name of the rule that triggered the approval request.
    pub rule: String,
    /// When the approval request was created.
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// When the approval request expires.
    pub expires_at: chrono::DateTime<chrono::Utc>,
    /// Current status: "pending", "approved", or "rejected".
    pub status: String,
    /// Who approved/rejected (if decided).
    pub decided_by: Option<String>,
    /// When the decision was made.
    pub decided_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Optional message from the rule.
    pub message: Option<String>,
    /// Whether the notification was successfully sent.
    #[serde(default)]
    pub notification_sent: bool,
}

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

const CHAIN_ANCESTRY_LABEL: &str = "acteon.chain.ancestry";
const CHAIN_PARENT_ID_LABEL: &str = "acteon.chain.parent_id";
const CHAIN_PARENT_STEP_LABEL: &str = "acteon.chain.parent_step";
const CHAIN_ROOT_ACTION_LABEL: &str = "acteon.chain.root_action_id";
const MAX_CHAIN_DISPATCH_DEPTH: usize = 8;

fn chain_ancestry(action: &Action) -> Vec<String> {
    action
        .metadata
        .labels
        .get(CHAIN_ANCESTRY_LABEL)
        .and_then(|value| serde_json::from_str::<Vec<String>>(value).ok())
        .unwrap_or_default()
}

fn chain_dispatch_failure(code: &str, message: String, retryable: bool) -> ActionOutcome {
    ActionOutcome::Failed(ActionError {
        code: code.to_owned(),
        message,
        retryable,
        attempts: 1,
    })
}

fn gateway_error_is_retryable(error: &GatewayError) -> bool {
    matches!(
        error,
        GatewayError::State(_)
            | GatewayError::Rule(_)
            | GatewayError::Provider(_)
            | GatewayError::LockFailed(_)
            | GatewayError::AuditWriteFailed(_)
    )
}

fn normalize_chain_dispatch_outcome(action_id: &str, outcome: ActionOutcome) -> ActionOutcome {
    match outcome {
        ActionOutcome::Failed(error) => ActionOutcome::Failed(error),
        ActionOutcome::CircuitOpen { provider, .. } => chain_dispatch_failure(
            "circuit_open",
            format!("dispatch circuit is open for provider {provider}"),
            true,
        ),
        ActionOutcome::Throttled { retry_after } => chain_dispatch_failure(
            "throttled",
            format!("dispatch throttled for {} ms", retry_after.as_millis()),
            true,
        ),
        ActionOutcome::QuotaExceeded { .. } => chain_dispatch_failure(
            "quota_exceeded",
            "dispatch blocked by quota policy".to_owned(),
            false,
        ),
        ActionOutcome::Executed(response) => {
            ActionOutcome::Executed(ProviderResponse::success(serde_json::json!({
                "outcome": "executed",
                "action_id": action_id,
                "body": response.body,
            })))
        }
        ActionOutcome::Rerouted {
            original_provider,
            new_provider,
            response,
        } => ActionOutcome::Executed(ProviderResponse::success(serde_json::json!({
            "outcome": "rerouted",
            "action_id": action_id,
            "original_provider": original_provider,
            "provider": new_provider,
            "body": response.body,
        }))),
        other => {
            let category = outcome_category(&other);
            ActionOutcome::Executed(ProviderResponse::success(serde_json::json!({
                "outcome": category,
                "action_id": action_id,
                "details": sanitize_outcome(&other),
            })))
        }
    }
}

fn chain_step_action_type(step: &ChainStepConfig) -> String {
    match step.kind() {
        StepKind::Dispatch(dispatch) => dispatch.action_type.clone(),
        _ => step.action_type.clone(),
    }
}

/// Public-facing approval status (does not expose the original action payload).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalStatus {
    /// The approval token.
    pub token: String,
    /// Current status.
    pub status: String,
    /// Rule that triggered the approval.
    pub rule: String,
    /// When the approval was created.
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// When the approval expires.
    pub expires_at: chrono::DateTime<chrono::Utc>,
    /// When the decision was made.
    pub decided_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Optional message.
    pub message: Option<String>,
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
/// 4. Release the lock and return the [`ActionOutcome`].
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

    /// Dispatch a single action through the full gateway pipeline.
    ///
    /// This acquires a per-action distributed lock, evaluates rules, and
    /// executes (or skips) the action according to the resulting verdict.
    #[instrument(
        skip(self),
        fields(
            action.id = %action.id,
            action.namespace = %action.namespace,
            action.provider = %action.provider,
        )
    )]
    pub async fn dispatch(
        &self,
        action: Action,
        caller: Option<&Caller>,
    ) -> Result<ActionOutcome, GatewayError> {
        self.dispatch_inner(action, caller, false, DispatchOrigin::External)
            .await
    }

    /// Dispatch with private host admission for final selected provider work.
    /// Rule modifications and routing happen before admission. This proof is
    /// passed explicitly and is not inherited by background or child work.
    pub async fn dispatch_with_execution_admission(
        &self,
        action: Action,
        caller: Option<&Caller>,
        execution_admission: &dyn ProviderExecutionAdmission,
    ) -> Result<ActionOutcome, GatewayError> {
        if !self.provider_execution.requires_authority() {
            return Ok(ActionOutcome::Failed(acteon_core::ActionError {
                code: "EXECUTION_MEDIATOR_REQUIRED".into(),
                message: "Execution admission requires an authority-enforcing mediator".into(),
                retryable: false,
                attempts: 0,
            }));
        }
        self.dispatch_pipeline(
            action,
            caller,
            false,
            DispatchOrigin::External,
            None,
            Some(execution_admission),
        )
        .await
    }

    /// Dispatch in dry-run mode: evaluates rules and returns the verdict without
    /// executing, recording state, or emitting audit records.
    pub async fn dispatch_dry_run(
        &self,
        action: Action,
        caller: Option<&Caller>,
    ) -> Result<ActionOutcome, GatewayError> {
        self.dispatch_inner(action, caller, true, DispatchOrigin::External)
            .await
    }

    /// Dispatch an internally synthesized action whose quota was already counted.
    /// Intended for trusted recurring/group consumers, never transport input.
    pub async fn dispatch_precounted_action(
        &self,
        action: Action,
    ) -> Result<ActionOutcome, GatewayError> {
        self.dispatch_inner(action, None, false, DispatchOrigin::Precounted)
            .await
    }

    /// Inner dispatch implementation shared by normal and dry-run modes.
    #[allow(clippy::too_many_lines)]
    #[instrument(
        name = "gateway.dispatch",
        skip(self, action, caller),
        fields(
            action.id = %action.id,
            action.namespace = %action.namespace,
            action.tenant = %action.tenant,
            action.provider = %action.provider,
            action.action_type = %action.action_type,
            dry_run,
        )
    )]
    pub(crate) async fn dispatch_inner(
        &self,
        action: Action,
        caller: Option<&Caller>,
        dry_run: bool,
        origin: DispatchOrigin,
    ) -> Result<ActionOutcome, GatewayError> {
        self.dispatch_pipeline(action, caller, dry_run, origin, None, None)
            .await
    }

    pub(crate) async fn dispatch_pipeline(
        &self,
        action: Action,
        caller: Option<&Caller>,
        dry_run: bool,
        origin: DispatchOrigin,
        admission: Option<&crate::admission::DispatchAttempt>,
        execution_admission: Option<&dyn ProviderExecutionAdmission>,
    ) -> Result<ActionOutcome, GatewayError> {
        let original = self.dlq.as_ref().map(|_| action.clone());
        let pipeline = Box::pin(self.dispatch_pipeline_inner(
            action,
            caller,
            dry_run,
            origin,
            admission,
            execution_admission,
        ));
        match original {
            Some(original) => acteon_executor::dlq::with_original_action(original, pipeline).await,
            None => pipeline.await,
        }
    }

    #[allow(clippy::too_many_lines)]
    async fn dispatch_pipeline_inner(
        &self,
        mut action: Action,
        caller: Option<&Caller>,
        dry_run: bool,
        origin: DispatchOrigin,
        admission: Option<&crate::admission::DispatchAttempt>,
        execution_admission: Option<&dyn ProviderExecutionAdmission>,
    ) -> Result<ActionOutcome, GatewayError> {
        let engine = self.rule_snapshot();
        if !dry_run && self.provider_execution.requires_authority() && execution_admission.is_none()
        {
            return Ok(ActionOutcome::Failed(acteon_core::ActionError {
                code: "EXECUTION_AUTHORITY_REQUIRED".into(),
                message: "Private execution admission is required".into(),
                retryable: false,
                attempts: 0,
            }));
        }
        // Chain causality labels are gateway-owned. Strip caller-supplied
        // values at the public boundary so an action cannot forge a parent
        // relationship or bypass ancestry/depth checks. Trusted redispatches
        // (chain and scheduled actions) retain the labels stamped internally.
        if origin == DispatchOrigin::External {
            for key in [
                CHAIN_ANCESTRY_LABEL,
                CHAIN_PARENT_ID_LABEL,
                CHAIN_PARENT_STEP_LABEL,
                CHAIN_ROOT_ACTION_LABEL,
            ] {
                action.metadata.labels.remove(key);
            }
        }

        self.metrics.increment_dispatched();
        let start = self.clock.monotonic();
        let dispatched_at = self.clock.now();
        let event_id = uuid::Uuid::now_v7().to_string();

        // 1. Build a lock name scoped to this specific action.
        let lock_name = format!(
            "dispatch:{}:{}:{}",
            action.namespace, action.tenant, action.id
        );

        // In dry-run mode, skip lock acquisition, state mutation, and audit.
        let mut guard = DispatchLockGuard(if dry_run {
            None
        } else {
            // 2. Acquire the distributed lock with a 30-second TTL and 5-second timeout.
            Some(
                self.lock
                    .acquire(&lock_name, Duration::from_secs(30), Duration::from_secs(5))
                    .await
                    .map_err(|e| GatewayError::LockFailed(e.to_string()))?,
            )
        });

        if !dry_run {
            info!("distributed lock acquired");
        }

        // 2b. Quota check (skip in dry-run mode).
        //
        // Degrade outcomes swap the action's provider and
        // re-enter the quota check so that (a) the fallback
        // provider's own budget is actually enforced and
        // (b) the dispatch path continues through rule
        // evaluation and execution on the fallback instead of
        // returning a misleading success-like "degraded" outcome
        // without ever sending the message. The hop limit caps
        // how many fallbacks a single dispatch can traverse so
        // a misconfigured chain of degrade policies cannot loop.
        if !dry_run && matches!(origin, DispatchOrigin::External | DispatchOrigin::Chain) {
            const MAX_QUOTA_DEGRADE_HOPS: usize = 3;
            let mut hops = 0usize;
            let mut terminal: Option<ActionOutcome> = None;
            loop {
                let principal = caller.map(|c| c.id.as_str());
                let outcome = if hops == 0 {
                    self.check_quota(&action, principal).await?
                } else {
                    // After a degrade swap, only re-evaluate
                    // provider-scoped policies so we do not
                    // double-charge the generic (tenant-wide)
                    // budget that already produced the initial
                    // degrade verdict.
                    self.check_quota_fallback(&action, principal).await?
                };
                let Some(outcome) = outcome else {
                    break;
                };
                match outcome {
                    ActionOutcome::QuotaExceeded {
                        ref overage_behavior,
                        ..
                    } if overage_behavior.starts_with("degrade:") => {
                        if hops >= MAX_QUOTA_DEGRADE_HOPS {
                            warn!(
                                hops,
                                "quota degrade hop limit reached — returning QuotaExceeded instead of cascading further"
                            );
                            terminal = Some(outcome);
                            break;
                        }
                        if let Some(fallback) = overage_behavior.strip_prefix("degrade:") {
                            info!(
                                from = %action.provider,
                                to = %fallback,
                                "quota exceeded — degrading to fallback provider"
                            );
                            action.provider = fallback.into();
                            hops += 1;
                            continue;
                        }
                        terminal = Some(outcome);
                        break;
                    }
                    _ => {
                        terminal = Some(outcome);
                        break;
                    }
                }
            }
            if let Some(outcome) = terminal {
                let dummy_verdict = RuleVerdict::Allow(None);
                if let Some(ref audit) = self.audit {
                    let record = build_audit_record(
                        self.clock.now(),
                        event_id.clone(),
                        &action,
                        &dummy_verdict,
                        &outcome,
                        dispatched_at,
                        self.clock.monotonic().saturating_sub(start),
                        self.effective_audit_ttl(&action.namespace, &action.tenant)
                            .await,
                        self.audit_store_payload,
                        caller,
                    );
                    self.emit_audit_record(audit, record).await;
                }
                let stream_event = StreamEvent {
                    id: event_id,
                    timestamp: dispatched_at,
                    event_type: StreamEventType::ActionDispatched {
                        outcome: sanitize_outcome(&outcome),
                        provider: action.provider.to_string(),
                    },
                    namespace: action.namespace.to_string(),
                    tenant: action.tenant.to_string(),
                    action_type: Some(action.action_type.clone()),
                    action_id: Some(action.id.to_string()),
                };
                let _ = self.stream_tx.send(stream_event);
                if let Some(g) = guard.take() {
                    let _ = g.release().await;
                }
                return Ok(outcome);
            }
        }

        // 2c. Apply pre-dispatch enrichments.
        // Lookups are read-only, so we run them even in dry-run mode to ensure
        // rule evaluation produces the same verdict as an actual dispatch.
        if !self.enrichments.is_empty() {
            crate::enrichment::apply_enrichments(
                &mut action,
                &self.enrichments,
                &self.resource_lookups,
            )
            .await?;
        }

        // 2d. Template rendering.
        // If the action has a template profile, render it and merge into payload.
        // This runs before rule evaluation so rules see the rendered payload.
        if let Some(ref profile_name) = action.template {
            let (profile, scoped_templates) = self
                .template_render_snapshot(&action.namespace, &action.tenant, profile_name)
                .ok_or_else(|| {
                    GatewayError::TemplateRender(format!(
                        "template profile not found: {profile_name}"
                    ))
                })?;
            let payload_snapshot = action.payload.clone();
            let attachments_snapshot = action.attachments.clone();

            let rendered = tokio::task::spawn_blocking(move || {
                crate::template_engine::render_profile(
                    &profile,
                    &scoped_templates,
                    &payload_snapshot,
                    &attachments_snapshot,
                )
            })
            .await
            .map_err(|e| GatewayError::TemplateRender(format!("render task panicked: {e}")))??;

            crate::template_engine::merge_rendered_into_payload(&mut action.payload, &rendered)?;
            debug!(profile = profile_name, "template profile rendered");
        }

        // 3. Build the evaluation context and evaluate rules.
        let mut eval_ctx = EvalContext::new(&action, self.state.as_ref(), &self.environment)
            .with_now(self.clock.now());
        if let Some(ref emb) = self.embedding {
            eval_ctx = eval_ctx.with_embedding(Arc::clone(emb));
        }
        let wasm_counters = if self.wasm_runtime.is_some() {
            let counters = Arc::new(acteon_rules::WasmEvalCounters::default());
            eval_ctx = eval_ctx.with_wasm_counters(Arc::clone(&counters));
            Some(counters)
        } else {
            None
        };
        if let Some(ref wasm) = self.wasm_runtime {
            eval_ctx = eval_ctx.with_wasm_runtime(Arc::clone(wasm));
        }
        if let Some(tz) = self.default_timezone {
            eval_ctx = eval_ctx.with_timezone(tz);
        }
        let verdict = engine.evaluate(&eval_ctx).await?;

        // Propagate WASM counters to gateway metrics.
        if let Some(ref counters) = wasm_counters {
            self.metrics
                .add_wasm_invocations(counters.invocation_count());
            self.metrics.add_wasm_errors(counters.error_count());
        }

        info!(?verdict, "rule evaluation complete");

        // 3b. LLM guardrail check (skipped for already-denied/suppressed verdicts).
        let verdict = self.apply_llm_guardrail(&engine, &action, verdict).await;

        // 3c. In dry-run mode, return early with the verdict without executing.
        if dry_run {
            let would_be_provider = match &verdict {
                RuleVerdict::Reroute {
                    target_provider, ..
                } => target_provider.clone(),
                _ => action.provider.to_string(),
            };
            return Ok(ActionOutcome::DryRun {
                verdict: verdict.as_tag().to_owned(),
                matched_rule: matched_rule_name(&verdict),
                would_be_provider,
            });
        }

        // 3d. Silence check — if the action matches an active silence,
        //     short-circuit to the Silenced outcome before executing the
        //     verdict. This preserves the rule verdict in the audit record
        //     while preventing actual provider delivery.
        if let Some(silence_id) = self.check_silence(&action) {
            self.metrics.increment_silenced();
            let outcome = ActionOutcome::Silenced {
                silence_id,
                matched_rule: matched_rule_name(&verdict),
            };

            // Emit audit + stream events and release the lock, mirroring
            // the happy-path tail below. We intentionally do not call
            // `execute_action` or any verdict handler.
            if let Some(ref audit) = self.audit {
                let record = build_audit_record(
                    self.clock.now(),
                    event_id.clone(),
                    &action,
                    &verdict,
                    &outcome,
                    dispatched_at,
                    self.clock.monotonic().saturating_sub(start),
                    self.effective_audit_ttl(&action.namespace, &action.tenant)
                        .await,
                    self.audit_store_payload,
                    caller,
                );
                self.emit_audit_record(audit, record).await;
            }

            let stream_event = StreamEvent {
                id: event_id,
                timestamp: dispatched_at,
                event_type: StreamEventType::ActionDispatched {
                    outcome: sanitize_outcome(&outcome),
                    provider: action.provider.to_string(),
                },
                namespace: action.namespace.to_string(),
                tenant: action.tenant.to_string(),
                action_type: Some(action.action_type.clone()),
                action_id: Some(action.id.to_string()),
            };
            let _ = self.stream_tx.send(stream_event);

            if let Some(guard) = guard.take() {
                guard
                    .release()
                    .await
                    .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
            }

            info!(?outcome, "dispatch complete (silenced)");
            return Ok(outcome);
        }

        // 3e. Time interval gating — if the matched rule references
        //     `mute_time_intervals` or `active_time_intervals`, evaluate
        //     them against the current wall-clock time and short-circuit
        //     to `Muted` when the schedule says the rule should not fire
        //     right now.
        let ti_decision = self.check_time_intervals_with_rules(
            &engine,
            action.namespace.as_str(),
            action.tenant.as_str(),
            crate::audit_helpers::rule_name_for_lookup(&verdict).as_deref(),
            self.clock.now(),
        );
        if let Some(interval_name) = ti_decision.interval_name() {
            self.metrics.increment_muted();
            let outcome = ActionOutcome::Muted {
                interval: interval_name.to_owned(),
                reason: ti_decision.reason().to_owned(),
                matched_rule: matched_rule_name(&verdict),
            };

            if let Some(ref audit) = self.audit {
                let record = build_audit_record(
                    self.clock.now(),
                    event_id.clone(),
                    &action,
                    &verdict,
                    &outcome,
                    dispatched_at,
                    self.clock.monotonic().saturating_sub(start),
                    self.effective_audit_ttl(&action.namespace, &action.tenant)
                        .await,
                    self.audit_store_payload,
                    caller,
                );
                self.emit_audit_record(audit, record).await;
            }

            let stream_event = StreamEvent {
                id: event_id,
                timestamp: dispatched_at,
                event_type: StreamEventType::ActionDispatched {
                    outcome: sanitize_outcome(&outcome),
                    provider: action.provider.to_string(),
                },
                namespace: action.namespace.to_string(),
                tenant: action.tenant.to_string(),
                action_type: Some(action.action_type.clone()),
                action_id: Some(action.id.to_string()),
            };
            let _ = self.stream_tx.send(stream_event);

            if let Some(guard) = guard.take() {
                guard
                    .release()
                    .await
                    .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
            }

            info!(?outcome, "dispatch complete (muted by time interval)");
            return Ok(outcome);
        }

        // 3f. Compliance fail-closed (pre-execution intent record).
        //     In `sync_audit_writes` mode, durably record the INTENT to handle
        //     this action *before* any provider side effect. If the record
        //     cannot be persisted we abort here — nothing executes, so there
        //     is no unaudited or duplicated side effect (the genuine
        //     compliance guarantee). Other deployments are unaffected: they
        //     keep the single post-execution (async, best-effort) outcome
        //     record written in step 5.
        if self.sync_audit_writes()
            && let Some(ref audit) = self.audit
        {
            let intent = build_intent_audit_record(
                format!("{event_id}-intent"),
                &action,
                &verdict,
                dispatched_at,
                self.effective_audit_ttl(&action.namespace, &action.tenant)
                    .await,
                self.audit_store_payload,
                caller,
            );
            if let Err(e) = audit.record(intent).await {
                warn!(error = %e, "intent audit write failed — failing dispatch closed before execution");
                // Release the lock before aborting so a retry is not blocked
                // until the lock TTL. Nothing has executed, so there is no
                // side effect to reconcile.
                if let Some(g) = guard.take() {
                    let _ = g.release().await;
                }
                return Err(GatewayError::AuditWriteFailed(e.to_string()));
            }
        }

        // Fence a superseded/expired durable attempt before operational effects.
        if let Some(attempt) = admission {
            self.verify_dispatch_attempt(attempt).await?;
        }

        // 4. Handle the verdict.
        let outcome = match &verdict {
            RuleVerdict::Allow(_) => self.execute_action(&action, execution_admission).await,
            RuleVerdict::Deduplicate { ttl_seconds } => {
                self.handle_dedup(&action, *ttl_seconds, execution_admission)
                    .await?
            }
            RuleVerdict::Suppress(rule) | RuleVerdict::Deny(rule) => {
                self.metrics.increment_suppressed();
                ActionOutcome::Suppressed { rule: rule.clone() }
            }
            RuleVerdict::Reroute {
                rule: _,
                target_provider,
            } => {
                self.handle_reroute(&action, target_provider, execution_admission)
                    .await?
            }
            RuleVerdict::Throttle {
                rule,
                max_count,
                window_seconds,
            } => {
                self.handle_throttle(
                    &action,
                    rule,
                    *max_count,
                    *window_seconds,
                    execution_admission,
                )
                .await?
            }
            RuleVerdict::Modify { rule: _, changes } => {
                let mut modified = action.clone();
                json_patch::merge(&mut modified.payload, changes);
                self.execute_action(&modified, execution_admission).await
            }
            RuleVerdict::StateMachine {
                rule: _,
                state_machine,
                fingerprint_fields,
            } => {
                self.handle_state_machine(&action, state_machine, fingerprint_fields)
                    .await?
            }
            RuleVerdict::Group {
                rule: _,
                group_by,
                group_wait_seconds,
                group_interval_seconds,
                repeat_interval_seconds,
                max_group_size,
                template: _,
            } => {
                self.handle_group(
                    &action,
                    group_by,
                    *group_wait_seconds,
                    *group_interval_seconds,
                    *repeat_interval_seconds,
                    *max_group_size,
                )
                .await?
            }
            RuleVerdict::RequestApproval {
                rule,
                notify_provider,
                timeout_seconds,
                message,
            } => {
                self.handle_request_approval(
                    &action,
                    rule,
                    notify_provider,
                    *timeout_seconds,
                    message.as_deref(),
                )
                .await?
            }
            RuleVerdict::Chain { rule: _, chain } => {
                let plan = match admission {
                    Some(attempt) => {
                        Some(self.prepare_admitted_chain(attempt, &action, chain).await?)
                    }
                    None => None,
                };
                self.handle_chain(&action, chain, caller, plan.as_ref(), execution_admission)
                    .await?
            }
            RuleVerdict::Schedule { .. } if origin == DispatchOrigin::Scheduled => {
                self.execute_action(&action, execution_admission).await
            }
            RuleVerdict::Schedule {
                rule: _,
                delay_seconds,
            } => self.handle_schedule(&action, *delay_seconds).await?,
        };

        // 5. Emit audit record (sync when compliance requires it, async otherwise).
        if let Some(ref audit) = self.audit {
            let record = build_audit_record(
                self.clock.now(),
                event_id.clone(),
                &action,
                &verdict,
                &outcome,
                dispatched_at,
                self.clock.monotonic().saturating_sub(start),
                self.effective_audit_ttl(&action.namespace, &action.tenant)
                    .await,
                self.audit_store_payload,
                caller,
            );
            self.emit_audit_record(audit, record).await;
        }

        // 6. Emit SSE stream event (fire-and-forget; no-op if no subscribers).
        //    The outcome is sanitized to strip provider response bodies,
        //    headers, and HMAC-signed approval URLs before broadcasting.
        if !dry_run {
            let stream_event = StreamEvent {
                id: event_id,
                timestamp: dispatched_at,
                event_type: StreamEventType::ActionDispatched {
                    outcome: sanitize_outcome(&outcome),
                    provider: action.provider.to_string(),
                },
                namespace: action.namespace.to_string(),
                tenant: action.tenant.to_string(),
                action_type: Some(action.action_type.clone()),
                action_id: Some(action.id.to_string()),
            };
            let _ = self.stream_tx.send(stream_event);
        }

        // 7. Release the lock explicitly (any earlier exit released via
        //    `DispatchLockGuard`'s `Drop`).
        if let Some(guard) = guard.take() {
            guard
                .release()
                .await
                .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
        }

        info!(?outcome, "dispatch complete");

        Ok(outcome)
    }

    /// Dispatch a batch of actions in parallel, collecting results.
    ///
    /// Actions are processed concurrently up to the executor's concurrency limit.
    /// Results are returned in the same order as the input actions.
    pub async fn dispatch_batch(
        &self,
        actions: Vec<Action>,
        caller: Option<&Caller>,
    ) -> Vec<Result<ActionOutcome, GatewayError>> {
        self.dispatch_batch_inner(actions, caller, false).await
    }

    /// Dispatch a batch in dry-run mode.
    pub async fn dispatch_batch_dry_run(
        &self,
        actions: Vec<Action>,
        caller: Option<&Caller>,
    ) -> Vec<Result<ActionOutcome, GatewayError>> {
        self.dispatch_batch_inner(actions, caller, true).await
    }

    /// Inner batch dispatch implementation.
    async fn dispatch_batch_inner(
        &self,
        actions: Vec<Action>,
        caller: Option<&Caller>,
        dry_run: bool,
    ) -> Vec<Result<ActionOutcome, GatewayError>> {
        use futures::stream::{self, StreamExt};

        // Process actions in parallel with bounded concurrency.
        // The executor already has its own concurrency limits, so we use a
        // reasonable batch concurrency here (e.g., 32 concurrent dispatches).
        //
        // `buffered` (as opposed to `buffer_unordered`) still runs up to
        // BATCH_CONCURRENCY futures concurrently but yields their results
        // in the same order they were submitted. This ordering guarantee
        // is part of the public contract — callers (server API batch
        // dispatch, client SDKs, simulation harness) index the result
        // vector position-by-position against the input vector. See the
        // server-side test `dispatch_batch_results_preserve_input_order`
        // and the gateway-level regression test
        // `dispatch_batch_preserves_order_under_latency_skew`.
        const BATCH_CONCURRENCY: usize = 32;

        stream::iter(actions)
            .map(|action| self.dispatch_inner(action, caller, dry_run, DispatchOrigin::External))
            .buffered(BATCH_CONCURRENCY)
            .collect()
            .await
    }

    /// Resolve the LLM policy string for the given action and verdict.
    ///
    /// Resolution order (most specific wins):
    /// 1. Rule metadata `llm_policy` key (per-rule override)
    /// 2. `self.llm_policies[action.action_type]` (per-action-type override)
    /// 3. `self.llm_policy` (global default)
    fn resolve_llm_policy(
        &self,
        engine: &RuleEngine,
        action: &Action,
        verdict: &RuleVerdict,
    ) -> String {
        // 1. Check rule metadata for llm_policy.
        if let Some(rule_name) = verdict.rule_name()
            && let Some(rule) = engine.rule_by_name(rule_name)
            && let Some(policy) = rule.metadata.get("llm_policy")
        {
            return policy.clone();
        }

        // 2. Check per-action-type policy map.
        if let Some(policy) = self.llm_policies.get(&action.action_type) {
            return policy.clone();
        }

        // 3. Global default.
        self.llm_policy.clone()
    }

    /// Apply the optional LLM guardrail to a verdict.
    ///
    /// Skips the LLM call if no evaluator is configured or if the verdict
    /// is already `Deny` or `Suppress`. On error, behaviour depends on
    /// `llm_fail_open`.
    #[instrument(name = "gateway.llm_guardrail", skip_all)]
    async fn apply_llm_guardrail(
        &self,
        engine: &RuleEngine,
        action: &Action,
        verdict: RuleVerdict,
    ) -> RuleVerdict {
        let Some(ref llm) = self.llm_evaluator else {
            return verdict;
        };

        // Skip LLM evaluation for already-denied/suppressed actions.
        if matches!(verdict, RuleVerdict::Deny(_) | RuleVerdict::Suppress(_)) {
            return verdict;
        }

        let policy = self.resolve_llm_policy(engine, action, &verdict);

        match llm.evaluate(action, &policy).await {
            Ok(response) => {
                if response.allowed {
                    self.metrics.increment_llm_guardrail_allowed();
                    verdict
                } else {
                    self.metrics.increment_llm_guardrail_denied();
                    info!(reason = %response.reason, "LLM guardrail denied action");
                    RuleVerdict::Deny(format!("LLM guardrail: {}", response.reason))
                }
            }
            Err(e) => {
                self.metrics.increment_llm_guardrail_errors();
                if self.llm_fail_open {
                    warn!(error = %e, "LLM guardrail error (fail-open), allowing action");
                    verdict
                } else {
                    warn!(error = %e, "LLM guardrail error (fail-closed), denying action");
                    RuleVerdict::Deny(format!("LLM guardrail unavailable: {e}"))
                }
            }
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

    /// Rule Playground where users test actions against the current rule set.
    ///
    /// **Note:** The Playground reads live production state (throttle counters,
    /// state-get values, etc.) unless overrides are provided in `mock_state`.
    /// Its results will change as production state changes. It is not a fully
    /// sandboxed environment.
    ///
    /// When `evaluate_all` is `true`, every enabled rule's condition is
    /// evaluated even after a match, giving a complete picture of how the
    /// entire rule set responds.
    ///
    /// When `evaluate_at` is `Some`, the provided timestamp overrides the
    /// evaluation clock, allowing time-travel debugging of time-sensitive
    /// rules (maintenance windows, weekday restrictions, etc.).
    pub async fn evaluate_rules(
        &self,
        action: &acteon_core::Action,
        include_disabled: bool,
        evaluate_all: bool,
        evaluate_at: Option<chrono::DateTime<chrono::Utc>>,
        mock_state: HashMap<String, String>,
    ) -> Result<acteon_rules::RuleEvaluationTrace, GatewayError> {
        let engine = self.rule_snapshot();
        let state_store: Box<dyn acteon_state::StateStore> = if mock_state.is_empty() {
            // No overrides: use the real store directly.
            Box::new(BorrowedStateStore(self.state.as_ref()))
        } else {
            Box::new(PlaygroundStateStore {
                inner: self.state.as_ref(),
                overrides: mock_state,
            })
        };

        let mut eval_ctx = EvalContext::new(action, state_store.as_ref(), &self.environment)
            .with_now(self.clock.now());
        if let Some(ts) = evaluate_at {
            eval_ctx = eval_ctx.with_now(ts);
        }
        if let Some(ref emb) = self.embedding {
            eval_ctx = eval_ctx.with_embedding(std::sync::Arc::clone(emb));
        }
        if let Some(ref wasm) = self.wasm_runtime {
            eval_ctx = eval_ctx.with_wasm_runtime(std::sync::Arc::clone(wasm));
        }
        if let Some(tz) = self.default_timezone {
            eval_ctx = eval_ctx.with_timezone(tz);
        }
        let mut trace = engine
            .evaluate_with_trace(&eval_ctx, include_disabled, evaluate_all)
            .await?;

        // If the matched rule is a Modify action, compute the resulting payload
        // by applying the JSON merge patch so the user can inspect the diff.
        if trace.verdict == "modify"
            && let Some(ref matched_name) = trace.matched_rule
            && let Some(rule) = engine.rules().iter().find(|r| &r.name == matched_name)
            && let acteon_rules::RuleAction::Modify { changes } = &rule.action
        {
            let mut patched = action.payload.clone();
            json_patch::merge(&mut patched, changes);
            trace.modified_payload = Some(patched);
        }

        // In evaluate_all mode, compute per-rule modify patches and a running
        // cumulative payload preview for each matched Modify rule.
        if evaluate_all {
            let mut running_payload = action.payload.clone();
            for entry in &mut trace.trace {
                if entry.result == acteon_rules::RuleTraceResult::Matched
                    && entry.action == "modify"
                    && let Some(rule) = engine.rules().iter().find(|r| r.name == entry.rule_name)
                    && let acteon_rules::RuleAction::Modify { changes } = &rule.action
                {
                    entry.modify_patch = Some(changes.clone());
                    json_patch::merge(&mut running_payload, changes);
                    entry.modified_payload_preview = Some(running_payload.clone());
                }
            }
        }

        Ok(trace)
    }

    // -- Quota enforcement methods moved to quota_enforcement.rs ---------------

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

    // -- Private helpers ------------------------------------------------------

    /// Walk the fallback chain for an open circuit, returning either the name
    /// of a healthy fallback provider or the list of fallbacks that were tried.
    async fn resolve_fallback_chain<'a>(
        &self,
        registry: &'a CircuitBreakerRegistry,
        start: &'a str,
    ) -> Result<&'a str, Vec<String>> {
        let mut fallback_chain = Vec::new();
        let mut visited = std::collections::HashSet::new();
        visited.insert(start);
        let mut current_name: &str = start;

        loop {
            let next_fallback = registry
                .get(current_name)
                .and_then(|cb| cb.config().fallback_provider.as_deref());

            let Some(fallback_name) = next_fallback else {
                break;
            };

            // Cycle detection (defense-in-depth; builder also validates).
            if !visited.insert(fallback_name) {
                break;
            }

            fallback_chain.push(fallback_name.to_string());

            if self.providers.get(fallback_name).is_none() {
                break;
            }

            // Check the fallback's circuit breaker.
            if let Some(fallback_cb) = registry.get(fallback_name) {
                let (fb_state, fb_transition) = fallback_cb.try_acquire_permit().await;
                if let Some((_from, _to)) = fb_transition {
                    self.metrics.increment_circuit_transitions();
                }
                if fb_state == crate::circuit_breaker::CircuitState::Open {
                    current_name = fallback_name;
                    continue;
                }
            }

            // Fallback is available (no CB or CB is closed/half-open).
            return Ok(fallback_name);
        }

        Err(fallback_chain)
    }

    /// Execute an action on a fallback provider and record the result.
    async fn execute_on_fallback(
        &self,
        action: &Action,
        registry: &CircuitBreakerRegistry,
        target_name: &str,
        execution_admission: Option<&dyn ProviderExecutionAdmission>,
        condition: Option<&ProviderDispatchCondition>,
    ) -> ActionOutcome {
        let target = self
            .providers
            .get(target_name)
            .expect("fallback provider existence checked in resolve_fallback_chain");

        debug!(
            provider = %action.provider,
            fallback = %target_name,
            "circuit open, rerouting to fallback provider"
        );
        let exec_start = self.clock.monotonic();
        let result = self
            .invoke_provider(
                action,
                &target,
                None,
                ProviderInvocationOrigin::Fallback,
                execution_admission,
                condition,
            )
            .await;
        let latency_us = u64::try_from(
            self.clock
                .monotonic()
                .saturating_sub(exec_start)
                .as_micros(),
        )
        .unwrap_or(u64::MAX);

        // Record per-provider metrics for the fallback provider.
        match &result {
            ActionOutcome::Executed(_) => {
                self.provider_metrics
                    .record_success(target_name, latency_us);
            }
            ActionOutcome::Failed(err) => {
                self.provider_metrics
                    .record_failure(target_name, latency_us, &err.message);
            }
            _ => {}
        }

        // Record result in the fallback provider's circuit breaker.
        if let Some(fallback_cb) = registry.get(target_name) {
            let fb_transition = match &result {
                ActionOutcome::Executed(_) => fallback_cb.record_success().await,
                ActionOutcome::Failed(err) if err.retryable => fallback_cb.record_failure().await,
                _ => None,
            };
            if fb_transition.is_some() {
                self.metrics.increment_circuit_transitions();
            }
        }

        self.metrics.increment_circuit_fallbacks();
        match result {
            ActionOutcome::Executed(ref resp) => ActionOutcome::Rerouted {
                original_provider: action.provider.to_string(),
                new_provider: target_name.to_string(),
                response: resp.clone(),
            },
            other => other,
        }
    }

    /// Look up the action's provider and execute through the executor.
    ///
    /// When a circuit breaker is configured for the provider and the circuit
    /// is open, the request is rejected immediately. If a fallback provider is
    /// configured, the gateway walks the fallback chain recursively until it
    /// finds a healthy provider or exhausts the chain.
    #[instrument(name = "gateway.execute_action", skip(self, action, execution_admission), fields(provider = %action.provider))]
    async fn execute_action(
        &self,
        action: &Action,
        execution_admission: Option<&dyn ProviderExecutionAdmission>,
    ) -> ActionOutcome {
        self.execute_action_condition(action, execution_admission, None)
            .await
    }

    async fn execute_action_condition(
        &self,
        action: &Action,
        execution_admission: Option<&dyn ProviderExecutionAdmission>,
        condition: Option<&ProviderDispatchCondition>,
    ) -> ActionOutcome {
        // Check circuit breaker before executing — walk the fallback chain.
        if let Some(ref registry) = self.circuit_breakers
            && let Some(cb) = registry.get(action.provider.as_str())
        {
            let (state, transition) = cb.try_acquire_permit().await;
            if let Some((_from, _to)) = transition {
                self.metrics.increment_circuit_transitions();
            }
            if state == crate::circuit_breaker::CircuitState::Open {
                match self
                    .resolve_fallback_chain(registry, action.provider.as_str())
                    .await
                {
                    Ok(target_name) => {
                        return self
                            .execute_on_fallback(
                                action,
                                registry,
                                target_name,
                                execution_admission,
                                condition,
                            )
                            .await;
                    }
                    Err(fallback_chain) => {
                        self.metrics.increment_circuit_open();
                        return ActionOutcome::CircuitOpen {
                            provider: action.provider.to_string(),
                            fallback_chain,
                        };
                    }
                }
            }
        }

        let Some(provider) = self.providers.get(action.provider.as_str()) else {
            self.metrics.increment_failed();
            return ActionOutcome::Failed(acteon_core::ActionError {
                code: "PROVIDER_NOT_FOUND".into(),
                message: format!("provider not found: {}", action.provider),
                retryable: false,
                attempts: 0,
            });
        };

        let (result, latency_us) = self
            .execute_provider(action, &provider, execution_admission, condition)
            .await;

        // Record per-provider metrics.
        match &result {
            ActionOutcome::Executed(_) => {
                self.provider_metrics
                    .record_success(action.provider.as_str(), latency_us);
            }
            ActionOutcome::Failed(err) => {
                self.provider_metrics.record_failure(
                    action.provider.as_str(),
                    latency_us,
                    &err.message,
                );
            }
            _ => {}
        }

        // Record result in circuit breaker.
        // Only retryable failures indicate provider health issues;
        // non-retryable errors (400, 401, 403) are client errors that
        // should not trip the circuit.
        if let Some(ref registry) = self.circuit_breakers
            && let Some(cb) = registry.get(action.provider.as_str())
        {
            let transition = match &result {
                ActionOutcome::Executed(_) => cb.record_success().await,
                ActionOutcome::Failed(err) if err.retryable => cb.record_failure().await,
                _ => None,
            };
            if transition.is_some() {
                self.metrics.increment_circuit_transitions();
            }
        }

        match &result {
            ActionOutcome::Executed(_) => self.metrics.increment_executed(),
            ActionOutcome::Failed(_) => self.metrics.increment_failed(),
            _ => {}
        }
        result
    }

    async fn execute_planned_chain_action(
        &self,
        chain: &ChainState,
        step_path: &[String],
        attempt: u32,
        action: &Action,
    ) -> ActionOutcome {
        if !self.provider_execution.requires_authority() {
            return self.execute_action(action, None).await;
        }
        let refused = || {
            ActionOutcome::Failed(acteon_core::ActionError {
                code: "CHAIN_EXECUTION_AUTHORITY_REFUSED".into(),
                message: "Chain lacks qualified execution provenance".into(),
                retryable: false,
                attempts: 0,
            })
        };
        let Some(boundary) = &self.chain_execution else {
            return refused();
        };
        let Ok(job_id) = uuid::Uuid::parse_str(&chain.chain_id) else {
            return refused();
        };
        let identity =
            serde_json::to_vec(&(job_id, step_path, attempt)).expect("typed attempt serializes");
        let admission = crate::planned_chain::PlannedChainAdmission {
            boundary: boundary.as_ref(),
            chain,
            step_path,
            logical_attempt: uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL, &identity),
            job_id,
        };
        self.execute_action(action, Some(&admission)).await
    }

    async fn observe_planned_chain_action(
        &self,
        chain: &ChainState,
        step_path: &[String],
        attempt: u32,
        action: &Action,
    ) -> Result<Option<ActionOutcome>, acteon_core::ActionError> {
        let refused = || acteon_core::ActionError {
            code: "CHAIN_OBSERVATION_REFUSED".into(),
            message: "Chain provider evidence could not be verified".into(),
            retryable: false,
            attempts: 0,
        };
        let boundary = self.chain_execution.as_ref().ok_or_else(refused)?;
        let selected = self
            .providers
            .get(action.provider.as_str())
            .ok_or_else(refused)?;
        let job_id = uuid::Uuid::parse_str(&chain.chain_id).map_err(|_| refused())?;
        let identity = serde_json::to_vec(&(job_id, step_path, attempt)).map_err(|_| refused())?;
        boundary
            .observe(acteon_executor::plan::engine::ChainProviderCall {
                namespace: &chain.namespace,
                tenant: &chain.tenant,
                job_id,
                chain_name: &chain.chain_name,
                origin: &chain.origin_action,
                step_path,
                logical_attempt: uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL, &identity),
                action,
                selected: &selected,
            })
            .await
    }

    async fn invoke_provider(
        &self,
        action: &Action,
        selected: &Arc<dyn acteon_provider::DynProvider>,
        context: Option<&acteon_provider::DispatchContext>,
        origin: ProviderInvocationOrigin,
        execution_admission: Option<&dyn ProviderExecutionAdmission>,
        condition: Option<&ProviderDispatchCondition>,
    ) -> ActionOutcome {
        let authority = if let Some(admission) = execution_admission {
            match admission
                .observe(ProviderInvocation {
                    action,
                    selected,
                    context,
                    origin,
                    authority: None,
                })
                .await
            {
                Ok(Some(outcome)) => return outcome,
                Ok(None) => {}
                Err(error) => return ActionOutcome::Failed(error),
            }
            match admission
                .admit(ProviderInvocation {
                    action,
                    selected,
                    context,
                    origin,
                    authority: None,
                })
                .await
            {
                Ok(authority) => Some(authority),
                Err(error) => return ActionOutcome::Failed(error),
            }
        } else {
            None
        };
        if let Some(condition) = condition {
            match self.check_provider_condition(condition).await {
                Ok(Some(outcome)) => return outcome,
                Ok(None) => {}
                Err(_) => {
                    return ActionOutcome::Failed(acteon_core::ActionError {
                        code: "DISPATCH_CONDITION_UNAVAILABLE".into(),
                        message: "Provider dispatch condition could not be verified".into(),
                        retryable: false,
                        attempts: 0,
                    });
                }
            }
        }
        self.provider_execution
            .execute(ProviderInvocation {
                action,
                selected,
                context,
                origin,
                authority: authority.as_ref(),
            })
            .await
    }

    async fn check_provider_condition(
        &self,
        condition: &ProviderDispatchCondition,
    ) -> Result<Option<ActionOutcome>, GatewayError> {
        match condition {
            ProviderDispatchCondition::Dedup { key, ttl } => {
                if self.state.check_and_set(key, "1", *ttl).await? {
                    Ok(None)
                } else {
                    self.metrics.increment_deduplicated();
                    Ok(Some(ActionOutcome::Deduplicated))
                }
            }
            ProviderDispatchCondition::Throttle {
                key,
                max_count,
                window_seconds,
            } => {
                let used = self
                    .state
                    .increment(key, 1, Some(Duration::from_secs(*window_seconds)))
                    .await?;
                let used = u64::try_from(used)
                    .map_err(|_| GatewayError::Configuration("negative throttle counter".into()))?;
                if used <= *max_count {
                    Ok(None)
                } else {
                    self.metrics.increment_throttled();
                    Ok(Some(ActionOutcome::Throttled {
                        retry_after: Duration::from_secs(*window_seconds),
                    }))
                }
            }
        }
    }

    /// Resolve attachments (if any) and execute the provider, returning the
    /// outcome along with the execution latency in microseconds.
    async fn execute_provider(
        &self,
        action: &Action,
        provider: &Arc<dyn acteon_provider::DynProvider>,
        execution_admission: Option<&dyn ProviderExecutionAdmission>,
        condition: Option<&ProviderDispatchCondition>,
    ) -> (ActionOutcome, u64) {
        // Resolve attachments and use context-aware execution if applicable.
        let dispatch_ctx = if !action.attachments.is_empty() && provider.supports_attachments() {
            match self.resolve_attachments(action) {
                Ok(resolved) => Some(acteon_provider::DispatchContext {
                    attachments: resolved,
                }),
                Err(e) => {
                    self.metrics.increment_failed();
                    return (
                        ActionOutcome::Failed(acteon_core::ActionError {
                            code: "ATTACHMENT_ERROR".into(),
                            message: e.to_string(),
                            retryable: false,
                            attempts: 0,
                        }),
                        0,
                    );
                }
            }
        } else {
            None
        };

        let exec_start = self.clock.monotonic();
        let result = self
            .invoke_provider(
                action,
                provider,
                dispatch_ctx.as_ref(),
                ProviderInvocationOrigin::Dispatch,
                execution_admission,
                condition,
            )
            .await;
        let latency_us = u64::try_from(
            self.clock
                .monotonic()
                .saturating_sub(exec_start)
                .as_micros(),
        )
        .unwrap_or(u64::MAX);
        (result, latency_us)
    }

    /// Handle the deduplication verdict: check state, execute only if new.
    #[instrument(name = "gateway.handle_dedup", skip(self, action, execution_admission))]
    async fn handle_dedup(
        &self,
        action: &Action,
        ttl_seconds: Option<u64>,
        execution_admission: Option<&dyn ProviderExecutionAdmission>,
    ) -> Result<ActionOutcome, GatewayError> {
        let dedup_key = action
            .dedup_key
            .as_deref()
            .unwrap_or_else(|| action.id.as_str());

        let state_key = StateKey::new(
            action.namespace.as_str(),
            action.tenant.as_str(),
            KeyKind::Dedup,
            dedup_key,
        );

        let ttl = ttl_seconds.map(Duration::from_secs);
        if execution_admission.is_some() {
            let condition = ProviderDispatchCondition::Dedup {
                key: state_key,
                ttl,
            };
            return Ok(self
                .execute_action_condition(action, execution_admission, Some(&condition))
                .await);
        }
        let is_new = self.state.check_and_set(&state_key, "1", ttl).await?;

        if is_new {
            Ok(self.execute_action(action, execution_admission).await)
        } else {
            self.metrics.increment_deduplicated();
            Ok(ActionOutcome::Deduplicated)
        }
    }

    /// Handle the reroute verdict: execute with the target provider.
    #[instrument(name = "gateway.handle_reroute", skip(self, action, execution_admission), fields(%target_provider))]
    async fn handle_reroute(
        &self,
        action: &Action,
        target_provider: &str,
        execution_admission: Option<&dyn ProviderExecutionAdmission>,
    ) -> Result<ActionOutcome, GatewayError> {
        let provider = self
            .providers
            .get(target_provider)
            .ok_or_else(|| GatewayError::ProviderNotFound(target_provider.to_owned()))?;

        let exec_start = self.clock.monotonic();
        let result = self
            .invoke_provider(
                action,
                &provider,
                None,
                ProviderInvocationOrigin::Reroute,
                execution_admission,
                None,
            )
            .await;
        let latency_us = u64::try_from(
            self.clock
                .monotonic()
                .saturating_sub(exec_start)
                .as_micros(),
        )
        .unwrap_or(u64::MAX);

        // Record per-provider metrics for the reroute target.
        match &result {
            ActionOutcome::Executed(_) => {
                self.provider_metrics
                    .record_success(target_provider, latency_us);
            }
            ActionOutcome::Failed(err) => {
                self.provider_metrics
                    .record_failure(target_provider, latency_us, &err.message);
            }
            _ => {}
        }

        match &result {
            ActionOutcome::Executed(resp) => {
                self.metrics.increment_rerouted();
                Ok(ActionOutcome::Rerouted {
                    original_provider: action.provider.to_string(),
                    new_provider: target_provider.to_owned(),
                    response: resp.clone(),
                })
            }
            ActionOutcome::Failed(_) => {
                self.metrics.increment_failed();
                Ok(result)
            }
            _ => Ok(result),
        }
    }

    /// Handle the throttle verdict: counter-based rate limiting.
    ///
    /// Uses the state store to maintain a sliding-window counter per rule name
    /// (scoped to namespace+tenant via [`StateKey`]). If the counter is within
    /// `max_count`, the action executes; otherwise it is throttled. On state
    /// store errors the method fails closed before provider execution.
    #[instrument(name = "gateway.handle_throttle", skip(self, action, execution_admission), fields(%rule, %max_count, %window_seconds))]
    async fn handle_throttle(
        &self,
        action: &Action,
        rule: &str,
        max_count: u64,
        window_seconds: u64,
        execution_admission: Option<&dyn ProviderExecutionAdmission>,
    ) -> Result<ActionOutcome, GatewayError> {
        let key = StateKey::new(
            action.namespace.as_str(),
            action.tenant.as_str(),
            KeyKind::RateLimit,
            rule,
        );
        let ttl = Some(Duration::from_secs(window_seconds));
        if execution_admission.is_some() {
            let condition = ProviderDispatchCondition::Throttle {
                key,
                max_count,
                window_seconds,
            };
            return Ok(self
                .execute_action_condition(action, execution_admission, Some(&condition))
                .await);
        }

        // A missing counter cannot authorize another effect.
        let new_count = self.state.increment(&key, 1, ttl).await?;
        let used = u64::try_from(new_count)
            .map_err(|_| GatewayError::Configuration("negative throttle counter".into()))?;

        if used <= max_count {
            Ok(self.execute_action(action, execution_admission).await)
        } else {
            self.metrics.increment_throttled();
            Ok(ActionOutcome::Throttled {
                retry_after: Duration::from_secs(window_seconds),
            })
        }
    }

    /// Handle the state machine verdict: track event lifecycle.
    #[allow(clippy::too_many_lines)]
    #[instrument(name = "gateway.handle_state_machine", skip_all)]
    async fn handle_state_machine(
        &self,
        action: &Action,
        state_machine_name: &str,
        fingerprint_fields: &[String],
    ) -> Result<ActionOutcome, GatewayError> {
        let state_machine = self.state_machines.get(state_machine_name).ok_or_else(|| {
            GatewayError::Configuration(format!("state machine not found: {state_machine_name}"))
        })?;

        // Compute fingerprint from action fields
        let fingerprint = if let Some(fp) = &action.fingerprint {
            fp.clone()
        } else {
            compute_fingerprint(action, fingerprint_fields)
        };

        // Acquire a lock on the fingerprint to prevent race conditions
        // between different actions affecting the same entity
        let lock_name = format!(
            "state:{}:{}:{}",
            action.namespace, action.tenant, fingerprint
        );
        let guard = self
            .lock
            .acquire(&lock_name, Duration::from_secs(30), Duration::from_secs(5))
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;

        // Get current state from state store
        let state_key = StateKey::new(
            action.namespace.as_str(),
            action.tenant.as_str(),
            KeyKind::EventState,
            &fingerprint,
        );

        let current_state = match self.state.get(&state_key).await? {
            Some(raw_val) => {
                // Decrypt if encrypted, then parse stored state JSON.
                let val = self.decrypt_state_value(&raw_val).unwrap_or(raw_val);
                if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&val) {
                    parsed
                        .get("state")
                        .and_then(|s| s.as_str())
                        .unwrap_or(&state_machine.initial_state)
                        .to_string()
                } else {
                    val
                }
            }
            None => state_machine.initial_state.clone(),
        };

        // Determine the target state from the action's status or use current state
        let target_state = action
            .status
            .clone()
            .unwrap_or_else(|| current_state.clone());

        // Validate state transition
        let (new_state, notify) = if current_state == target_state {
            // No transition needed
            (current_state.clone(), false)
        } else if state_machine.is_transition_allowed(&current_state, &target_state) {
            let transition = state_machine.get_transition(&current_state, &target_state);
            let should_notify = transition.is_some_and(|t| t.on_transition.notify);
            (target_state, should_notify)
        } else {
            debug!(
                from = %current_state,
                to = %target_state,
                "invalid state transition, keeping current state"
            );
            (current_state.clone(), false)
        };

        // Store updated state (encrypted if encryptor is configured)
        let state_value = serde_json::json!({
            "state": &new_state,
            "fingerprint": &fingerprint,
            "updated_at": self.clock.now().to_rfc3339(),
            "action_type": &action.action_type,
        });
        let state_value_str = self.encrypt_state_value(&state_value.to_string())?;
        self.state.set(&state_key, &state_value_str, None).await?;

        // Update active events index for inhibition lookups
        let active_key = StateKey::new(
            action.namespace.as_str(),
            action.tenant.as_str(),
            KeyKind::ActiveEvents,
            &action.action_type,
        );
        let active_value = serde_json::json!({
            "state": &new_state,
            "fingerprint": &fingerprint,
        });
        let active_value_str = self.encrypt_state_value(&active_value.to_string())?;
        self.state.set(&active_key, &active_value_str, None).await?;

        // Create timeout entry if the new state has a configured timeout
        if let Some(timeout_config) = state_machine.get_timeout_for_state(&new_state) {
            #[allow(clippy::cast_possible_wrap)]
            let expires_at =
                self.clock.now() + chrono::Duration::seconds(timeout_config.after_seconds as i64);
            let timeout_key = StateKey::new(
                action.namespace.as_str(),
                action.tenant.as_str(),
                KeyKind::EventTimeout,
                &fingerprint,
            );
            let timeout_value = serde_json::json!({
                "fingerprint": &fingerprint,
                "state_machine": state_machine_name,
                "current_state": &new_state,
                "transition_to": &timeout_config.transition_to,
                "expires_at": expires_at.to_rfc3339(),
                "created_at": self.clock.now().to_rfc3339(),
                "trace_context": &action.trace_context,
            });
            let timeout_value_str = self.encrypt_state_value(&timeout_value.to_string())?;
            self.state
                .set(&timeout_key, &timeout_value_str, None)
                .await?;

            // Add to timeout index for efficient O(log N) queries
            self.state
                .index_timeout(&timeout_key, expires_at.timestamp_millis())
                .await?;

            debug!(
                fingerprint = %fingerprint,
                state = %new_state,
                timeout_seconds = timeout_config.after_seconds,
                "created timeout entry"
            );
        } else {
            // Clear any existing timeout if the new state has no timeout
            let timeout_key = StateKey::new(
                action.namespace.as_str(),
                action.tenant.as_str(),
                KeyKind::EventTimeout,
                &fingerprint,
            );
            let _ = self.state.delete(&timeout_key).await;
            // Also remove from index (ignore errors if not present)
            let _ = self.state.remove_timeout_index(&timeout_key).await;
        }

        // Release the fingerprint lock
        guard
            .release()
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;

        // Emit a top-level ActionStatusChanged so /v1/subscribe consumers
        // see dispatch-driven transitions without parsing the nested
        // ActionDispatched.outcome. Only fire on real transitions —
        // no-ops (target == current) would be noise.
        if current_state != new_state {
            self.emit_stream_event(StreamEvent {
                id: uuid::Uuid::now_v7().to_string(),
                timestamp: self.clock.now(),
                event_type: StreamEventType::ActionStatusChanged {
                    action_id: action.id.to_string(),
                    fingerprint: fingerprint.clone(),
                    state_machine: state_machine_name.to_string(),
                    previous_status: current_state.clone(),
                    new_status: new_state.clone(),
                },
                namespace: action.namespace.to_string(),
                tenant: action.tenant.to_string(),
                action_type: Some(action.action_type.clone()),
                action_id: Some(action.id.to_string()),
            });
        }

        Ok(ActionOutcome::StateChanged {
            fingerprint,
            previous_state: current_state,
            new_state,
            notify,
        })
    }

    /// Compute the HMAC-SHA256 signature for an approval using a specific key.
    ///
    /// The message uses length-prefixed fields to prevent canonicalization
    /// attacks (e.g., `ns="a:b", tenant="c"` vs `ns="a", tenant="b:c"`).
    /// The `expires_at` timestamp binds the signature to a specific expiry
    /// window so leaked links cannot be replayed after expiration.
    fn compute_approval_sig_with_key(
        key: &ApprovalKey,
        ns: &str,
        tenant: &str,
        id: &str,
        expires_at: i64,
    ) -> String {
        let msg = format!(
            "{}:{}\n{}:{}\n{}:{}\n{}",
            ns.len(),
            ns,
            tenant.len(),
            tenant,
            id.len(),
            id,
            expires_at,
        );
        let mut mac = HmacSha256::new_from_slice(&key.secret).expect("HMAC accepts any key size");
        mac.update(msg.as_bytes());
        hex::encode(mac.finalize().into_bytes())
    }

    /// Compute the HMAC-SHA256 signature using the current signing key.
    ///
    /// Returns `(signature, kid)` so that the kid can be appended to URLs.
    fn compute_approval_sig(
        &self,
        ns: &str,
        tenant: &str,
        id: &str,
        expires_at: i64,
    ) -> (String, String) {
        let current = self.approval_keys.current();
        let sig = Self::compute_approval_sig_with_key(current, ns, tenant, id, expires_at);
        (sig, current.kid.clone())
    }

    /// Verify the HMAC-SHA256 signature for an approval.
    ///
    /// If `kid` is `Some`, only the matching key is tried. If `kid` is `None`,
    /// all keys are tried in order for backward compatibility with URLs
    /// generated before key rotation was introduced.
    fn verify_approval_sig(
        &self,
        ns: &str,
        tenant: &str,
        id: &str,
        expires_at: i64,
        sig: &str,
        kid: Option<&str>,
    ) -> bool {
        let keys_to_try: Vec<&ApprovalKey> = if let Some(kid) = kid {
            match self.approval_keys.get(kid) {
                Some(key) => vec![key],
                None => return false,
            }
        } else {
            self.approval_keys.all().iter().collect()
        };

        for key in keys_to_try {
            let expected = Self::compute_approval_sig_with_key(key, ns, tenant, id, expires_at);
            // Constant-time comparison — no early return on length
            // mismatch, no branching on byte values.
            if subtle::ConstantTimeEq::ct_eq(expected.as_bytes(), sig.as_bytes()).into() {
                return true;
            }
        }
        false
    }

    /// Handle the request approval verdict: store approval record, send notification, return pending.
    #[allow(clippy::too_many_lines)]
    #[instrument(name = "gateway.handle_request_approval", skip_all, fields(%rule, %notify_provider))]
    async fn handle_request_approval(
        &self,
        action: &Action,
        rule: &str,
        notify_provider: &str,
        timeout_seconds: u64,
        message: Option<&str>,
    ) -> Result<ActionOutcome, GatewayError> {
        // Generate a UUID as the approval ID
        let id = uuid::Uuid::new_v4().to_string();

        let now = self.clock.now();
        #[allow(clippy::cast_possible_wrap)]
        let expires_at = now + chrono::Duration::seconds(timeout_seconds as i64);
        let ttl = Some(Duration::from_secs(timeout_seconds));

        // Compute HMAC signature (includes expires_at to bind sig to this TTL)
        let expires_ts = approval_signature_expiry(expires_at);
        let (sig, kid) = self.compute_approval_sig(
            action.namespace.as_str(),
            action.tenant.as_str(),
            &id,
            expires_ts,
        );

        // Build the approval record
        let record = ApprovalRecord {
            action: action.clone(),
            token: id.clone(),
            rule: rule.to_owned(),
            created_at: now,
            expires_at,
            status: "pending".to_string(),
            decided_by: None,
            decided_at: None,
            message: message.map(String::from),
            notification_sent: false, // updated below
        };

        let record_json = serde_json::to_string(&record).map_err(|e| {
            GatewayError::Configuration(format!("failed to serialize approval: {e}"))
        })?;
        let record_encrypted = self.encrypt_state_value(&record_json)?;

        // Store the approval record keyed by namespace:tenant:approval:id
        let approval_key = StateKey::new(
            action.namespace.as_str(),
            action.tenant.as_str(),
            KeyKind::Approval,
            &id,
        );
        self.state
            .set(&approval_key, &record_encrypted, ttl)
            .await?;

        // Store pending approvals index by action ID
        let pending_key = StateKey::new(
            action.namespace.as_str(),
            action.tenant.as_str(),
            KeyKind::PendingApprovals,
            action.id.as_str(),
        );
        let pending_val = serde_json::json!({
            "token": &id,
            "created_at": now.to_rfc3339(),
            "expires_at": expires_at.to_rfc3339(),
        });
        self.state
            .set(&pending_key, &pending_val.to_string(), ttl)
            .await?;

        // Approval routes derive context from the recipient's credential.
        let external_url = self.external_url.as_deref().unwrap_or_else(|| {
            warn!("`external_url` not configured, using http://localhost:8080");
            "http://localhost:8080"
        });

        if !external_url.starts_with("https://") {
            warn!(url = %external_url, "external_url is not HTTPS - approval links will not be secure");
        }

        let approve_url = format!(
            "{external_url}/v1/approvals/{id}/approve?sig={sig}&expires_at={expires_ts}&kid={kid}"
        );
        let reject_url = format!(
            "{external_url}/v1/approvals/{id}/reject?sig={sig}&expires_at={expires_ts}&kid={kid}"
        );

        let notification_payload = serde_json::json!({
            "subject": format!("Approval Required: {}", action.action_type),
            "body": format!(
                "Action '{}' requires approval.\n\nReason: {}\n\nApprove: {}\nReject: {}",
                action.action_type,
                message.unwrap_or("Approval required"),
                approve_url,
                reject_url,
            ),
            "approval_url": &approve_url,
            "reject_url": &reject_url,
            "action_id": action.id.to_string(),
            "action_type": &action.action_type,
            "namespace": action.namespace.to_string(),
            "tenant": action.tenant.to_string(),
            "expires_at": expires_at.to_rfc3339(),
        });

        // Execute notification directly via provider (bypass rules)
        let mut notification_sent = false;
        if let Some(provider) = self.providers.get(notify_provider) {
            let notification = Action::new(
                action.namespace.as_str(),
                action.tenant.as_str(),
                notify_provider,
                "approval_notification",
                notification_payload,
            );
            let result = self
                .invoke_provider(
                    &notification,
                    &provider,
                    None,
                    ProviderInvocationOrigin::ApprovalNotification,
                    None,
                    None,
                )
                .await;
            if let ActionOutcome::Failed(err) = &result {
                error!(
                    error = %err.message,
                    "approval notification failed, approval is pending but human may not receive the link"
                );
            } else {
                notification_sent = true;
                info!("approval notification sent via {notify_provider}");
            }
        } else {
            error!(
                provider = %notify_provider,
                "notification provider not found, approval is pending but human will not receive the link"
            );
        }

        // Update the record with notification status
        if notification_sent {
            let mut updated = record;
            updated.notification_sent = true;
            let updated_json = serde_json::to_string(&updated).map_err(|e| {
                GatewayError::Configuration(format!("failed to serialize approval: {e}"))
            })?;
            let updated_encrypted = self.encrypt_state_value(&updated_json)?;
            self.state
                .set(&approval_key, &updated_encrypted, ttl)
                .await?;
        }

        self.metrics.increment_pending_approval();

        Ok(ActionOutcome::PendingApproval {
            approval_id: id,
            expires_at,
            approve_url,
            reject_url,
            notification_sent,
        })
    }

    /// Handle the group verdict: add event to group for batched notification.
    #[instrument(name = "gateway.handle_group", skip_all)]
    #[allow(clippy::too_many_arguments)]
    async fn handle_group(
        &self,
        action: &Action,
        group_by: &[String],
        group_wait_seconds: u64,
        group_interval_seconds: u64,
        repeat_interval_seconds: Option<u64>,
        max_group_size: usize,
    ) -> Result<ActionOutcome, GatewayError> {
        let (group_id, group_key, group_size, notify_at) = self
            .group_manager
            .add_to_group(
                action,
                group_by,
                group_wait_seconds,
                group_interval_seconds,
                repeat_interval_seconds,
                max_group_size,
                self.state.as_ref(),
                self.payload_encryptor.as_deref(),
            )
            .await?;

        self.emit_stream_event(StreamEvent {
            id: uuid::Uuid::now_v7().to_string(),
            timestamp: self.clock.now(),
            event_type: StreamEventType::GroupEventAdded {
                group_id: group_id.clone(),
                group_key: group_key.clone(),
                event_count: group_size,
            },
            namespace: action.namespace.to_string(),
            tenant: action.tenant.to_string(),
            action_type: Some(action.action_type.clone()),
            action_id: Some(action.id.to_string()),
        });

        Ok(ActionOutcome::Grouped {
            group_id,
            group_size,
            notify_at,
        })
    }

    /// Maximum allowed delay for scheduled actions (7 days).
    ///
    /// Prevents unbounded state store growth from actions scheduled far into the
    /// future. Rules should use reasonable delays; anything longer than a week is
    /// likely a misconfiguration.
    const MAX_SCHEDULE_DELAY_SECONDS: u64 = 7 * 24 * 60 * 60;

    /// Handle the schedule verdict: store the action for delayed execution.
    ///
    /// The action is persisted in the state store with a `ScheduledAction` key
    /// and indexed in the `PendingScheduled` index for efficient polling by the
    /// background processor. Active records persist until acknowledged; completed
    /// records receive a retention TTL and orphan discovery indexes are repaired.
    #[instrument(
        name = "gateway.handle_schedule",
        skip(self, action),
        fields(delay_seconds)
    )]
    async fn handle_schedule(
        &self,
        action: &Action,
        delay_seconds: u64,
    ) -> Result<ActionOutcome, GatewayError> {
        // Validate delay bounds.
        if delay_seconds == 0 {
            return Err(GatewayError::Configuration(
                "scheduled delay must be at least 1 second".to_string(),
            ));
        }
        if delay_seconds > Self::MAX_SCHEDULE_DELAY_SECONDS {
            return Err(GatewayError::Configuration(format!(
                "scheduled delay {delay_seconds}s exceeds maximum of {}s (7 days)",
                Self::MAX_SCHEDULE_DELAY_SECONDS
            )));
        }

        // Reject re-scheduling of already-scheduled actions to prevent infinite loops.
        if action
            .payload
            .get("_scheduled_dispatch")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
        {
            warn!(
                action_id = %action.id,
                "rejecting re-schedule of already-scheduled action"
            );
            return Err(GatewayError::Configuration(
                "cannot re-schedule an already-scheduled action".to_string(),
            ));
        }

        let now = self.clock.now();
        #[allow(clippy::cast_possible_wrap)]
        let scheduled_for = now + chrono::Duration::seconds(delay_seconds as i64);
        let action_id = uuid::Uuid::new_v4().to_string();

        // Active deliveries remain durable until an outcome is persisted. A
        // lost discovery-index write is repaired by the cleanup worker.
        let ttl = None;

        // Persist the scheduled action data.
        let sched_key = StateKey::new(
            action.namespace.as_str(),
            action.tenant.as_str(),
            KeyKind::ScheduledAction,
            &action_id,
        );
        let sched_data = serde_json::json!({
            "action_id": &action_id,
            "action": action,
            "scheduled_for": scheduled_for.to_rfc3339(),
            "created_at": now.to_rfc3339(),
        });
        let sched_value = self.encrypt_state_value(&sched_data.to_string())?;
        self.state.set(&sched_key, &sched_value, ttl).await?;

        // Add to pending scheduled index using the timeout index mechanism.
        let pending_key = StateKey::new(
            action.namespace.as_str(),
            action.tenant.as_str(),
            KeyKind::PendingScheduled,
            &action_id,
        );
        self.state
            .set(
                &pending_key,
                &scheduled_for.timestamp_millis().to_string(),
                ttl,
            )
            .await?;
        self.state
            .index_timeout(&pending_key, scheduled_for.timestamp_millis())
            .await?;

        self.metrics.increment_scheduled();

        info!(
            action_id = %action_id,
            scheduled_for = %scheduled_for,
            delay_seconds = delay_seconds,
            "action scheduled for delayed execution"
        );

        Ok(ActionOutcome::Scheduled {
            action_id,
            scheduled_for,
        })
    }

    /// Handle the chain verdict: create chain state and start async execution.
    #[allow(clippy::too_many_lines)]
    #[instrument(name = "gateway.handle_chain", skip(self, action, execution_admission), fields(%chain_name))]
    pub(crate) async fn handle_chain(
        &self,
        action: &Action,
        chain_name: &str,
        caller: Option<&Caller>,
        admitted: Option<&crate::admission::AdmittedChain>,
        execution_admission: Option<&dyn ProviderExecutionAdmission>,
    ) -> Result<ActionOutcome, GatewayError> {
        let governed = self.provider_execution.requires_authority();
        let mut ancestry = if governed {
            Vec::new()
        } else {
            chain_ancestry(action)
        };
        if ancestry.iter().any(|ancestor| ancestor == chain_name) {
            return Err(GatewayError::ChainError(format!(
                "chain dispatch cycle detected: {} -> {chain_name}",
                ancestry.join(" -> ")
            )));
        }
        if ancestry.len() >= MAX_CHAIN_DISPATCH_DEPTH {
            return Err(GatewayError::ChainError(format!(
                "chain dispatch depth exceeds maximum of {MAX_CHAIN_DISPATCH_DEPTH}"
            )));
        }
        ancestry.push(chain_name.to_owned());

        let parent_chain_id = if governed {
            None
        } else {
            action.metadata.labels.get(CHAIN_PARENT_ID_LABEL).cloned()
        };
        let parent_step_index = (!governed)
            .then(|| {
                action
                    .metadata
                    .labels
                    .get(CHAIN_PARENT_STEP_LABEL)
                    .and_then(|value| value.parse::<usize>().ok())
            })
            .flatten();
        let mut origin_action = action.clone();
        if !governed {
            origin_action.metadata.labels.insert(
                CHAIN_ANCESTRY_LABEL.to_owned(),
                serde_json::to_string(&ancestry).expect("a string vector always serializes"),
            );
            origin_action
                .metadata
                .labels
                .entry(CHAIN_ROOT_ACTION_LABEL.to_owned())
                .or_insert_with(|| action.id.to_string());
        }

        let chain_config = match admitted {
            Some(plan) => plan.config.clone(),
            None => self.chain_domain.get(chain_name).ok_or_else(|| {
                GatewayError::ChainError(format!("chain configuration not found: {chain_name}"))
            })?,
        };

        if chain_config.steps.is_empty() {
            return Err(GatewayError::ChainError(format!(
                "chain '{chain_name}' has no steps"
            )));
        }

        let chain_id = admitted.map_or_else(
            || {
                if governed {
                    let identity = serde_json::to_vec(&(
                        action.namespace.as_str(),
                        action.tenant.as_str(),
                        action.id.to_string(),
                        chain_name,
                    ))
                    .expect("string tuple serializes");
                    uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL, &identity).to_string()
                } else {
                    uuid::Uuid::new_v4().to_string()
                }
            },
            |plan| plan.chain_id.clone(),
        );
        if governed {
            let boundary = self.chain_execution.as_ref().ok_or_else(|| {
                GatewayError::ChainError(
                    "configured host has no durable chain execution boundary".into(),
                )
            })?;
            let job_id = uuid::Uuid::parse_str(&chain_id)
                .map_err(|_| GatewayError::ChainError("invalid admitted chain identity".into()))?;
            if let Some(admission) = execution_admission {
                let mut definitions = self.chain_domain.definitions();
                definitions.insert(chain_name.to_owned(), chain_config.clone());
                admission
                    .admit_chain(job_id, action, chain_name, &definitions)
                    .await
                    .map_err(|_| {
                        GatewayError::ChainError("complete chain plan admission refused".into())
                    })?;
            }
            let job = boundary
                .recover_job(action.namespace.as_str(), action.tenant.as_str(), job_id)
                .await
                .map_err(|_| {
                    GatewayError::ChainError("chain lacks admitted durable provenance".into())
                })?;
            if job.root_definition().name != chain_name
                || acteon_executor::governed::governed_provider_input_digest(job.origin()).ok()
                    != acteon_executor::governed::governed_provider_input_digest(action).ok()
            {
                return Err(GatewayError::ChainError(
                    "chain work differs from admitted provenance".into(),
                ));
            }
        }
        let now = self.clock.now();
        let total_steps = chain_config.steps.len();
        let first_step = chain_config.steps[0].name.clone();

        #[allow(clippy::cast_possible_wrap)]
        let expires_at = chain_config
            .timeout_seconds
            .map(|secs| now + chrono::Duration::seconds(secs as i64));

        // Validate chain configuration if it uses branching.
        if chain_config.has_branches() {
            let validation_errors = chain_config.validate();
            if !validation_errors.is_empty() {
                return Err(GatewayError::ChainError(format!(
                    "invalid chain configuration '{}': {}",
                    chain_name,
                    validation_errors.join("; ")
                )));
            }
        }

        let mut chain_state = ChainState {
            state_version: None,
            history_retention: None,
            chain_id: chain_id.clone(),
            chain_name: chain_name.to_owned(),
            origin_action,
            current_step: 0,
            total_steps,
            status: ChainStatus::Running,
            terminal_outcome: None,
            step_results: vec![None; total_steps],
            started_at: now,
            updated_at: now,
            expires_at,
            namespace: action.namespace.to_string(),
            tenant: action.tenant.to_string(),
            cancel_reason: None,
            cancelled_by: None,
            cancellation_handoff: None,
            execution_path: vec![first_step.clone()],
            parent_chain_id,
            parent_step_index,
            child_chain_ids: Vec::new(),
            task_id: None,
            parallel_state: None,
            parallel_sub_results: HashMap::new(),
            step_attempts: vec![0; total_steps],
            step_history: vec![Vec::new(); total_steps],
            caller: caller.cloned(),
            chain_version: chain_config.version,
            // Pinned definitions live in the shared store (written once
            // per version below) — embedding them per execution multiplied
            // every chain-state persist by the definition size.
            config_snapshot: None,
            dispatch_receipt_id: admitted.map(|plan| plan.receipt_id.clone()),
            search_attributes: action
                .metadata
                .labels
                .iter()
                .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
                .collect(),
            wait_state: None,
        };

        // Pin the definition before any state is persisted: an execution
        // must never exist without its version being resolvable.
        if admitted.is_some() {
            self.pin_admitted_chain_definition(action, &chain_config)
                .await?;
        } else {
            self.pin_chain_definition(
                action.namespace.as_str(),
                action.tenant.as_str(),
                &chain_config,
            )
            .await?;
        }

        // Persist chain state.
        let chain_key = StateKey::new(
            action.namespace.as_str(),
            action.tenant.as_str(),
            KeyKind::Chain,
            &chain_id,
        );
        if let Err(error) = self
            .persist_chain_state(&chain_key, &mut chain_state, None)
            .await
        {
            if admitted.is_none() && !governed {
                return Err(error);
            }
            let existing = self
                .get_chain_status(action.namespace.as_str(), action.tenant.as_str(), &chain_id)
                .await?
                .ok_or(error)?;
            if existing.chain_name != chain_name
                || existing.origin_action.id != action.id
                || existing.chain_version != chain_config.version
            {
                return Err(GatewayError::ChainError(
                    "admitted chain identity mismatch".into(),
                ));
            }
            if existing.dispatch_receipt_id.as_deref()
                != admitted.map(|plan| plan.receipt_id.as_str())
            {
                return Err(GatewayError::ChainError(
                    "admitted chain receipt mismatch".into(),
                ));
            }
            self.append_admitted_chain_start_history(&existing).await?;
            if existing.status.is_active() {
                self.repair_chain_discovery(&existing).await?;
            }
            return Ok(ActionOutcome::ChainStarted {
                chain_id,
                chain_name: chain_name.to_owned(),
                total_steps,
                first_step,
            });
        }

        self.initialize_execution_history(
            action.namespace.as_str(),
            action.tenant.as_str(),
            &chain_id,
        )
        .await?;
        if admitted.is_some() {
            self.append_admitted_chain_start_history(&chain_state)
                .await?;
        } else {
            self.append_execution_history(
                action.namespace.as_str(),
                action.tenant.as_str(),
                &chain_id,
                ExecutionEventType::ExecutionStarted {
                    name: chain_name.to_owned(),
                    version: chain_config.version,
                    input: action.payload.clone(),
                },
                None,
            )
            .await;
        }

        // Add to pending chains index.
        let pending_key = StateKey::new(
            action.namespace.as_str(),
            action.tenant.as_str(),
            KeyKind::PendingChains,
            &chain_id,
        );
        let pending_val = serde_json::json!({
            "chain_id": &chain_id,
            "chain_name": chain_name,
            "started_at": now.to_rfc3339(),
        });
        self.state
            .set(&pending_key, &pending_val.to_string(), None)
            .await?;
        let ready_at = chain_config.steps[0]
            .delay_seconds
            .map_or(0, |d| now.timestamp_millis() + (d.cast_signed() * 1000));
        self.state.index_chain_ready(&pending_key, ready_at).await?;

        self.metrics.increment_chains_started();

        info!(
            chain_id = %chain_id,
            chain_name = %chain_name,
            total_steps = total_steps,
            "chain execution started"
        );

        Ok(ActionOutcome::ChainStarted {
            chain_id,
            chain_name: chain_name.to_owned(),
            total_steps,
            first_step,
        })
    }

    /// Advance a chain execution by running the next pending step.
    ///
    /// This method is called by the background processor to resume chain
    /// execution after the initial dispatch or a crash.
    #[allow(clippy::too_many_lines)]
    #[instrument(name = "gateway.advance_chain", skip(self), fields(%namespace, %tenant, %chain_id))]
    pub async fn advance_chain(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
    ) -> Result<(), GatewayError> {
        let chain_key = StateKey::new(namespace, tenant, KeyKind::Chain, chain_id);

        // Acquire a lock to prevent concurrent advancement.
        let lock_name = format!("chain:{chain_id}");
        let guard = self
            .lock
            .acquire(&lock_name, Duration::from_secs(60), Duration::from_secs(5))
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;

        // Load current chain state.
        let mut chain_state = self
            .get_chain_status(namespace, tenant, chain_id)
            .await?
            .ok_or_else(|| {
                GatewayError::ChainError(format!("chain state not found: {chain_id}"))
            })?;

        // Remove from the ready index to prevent double-scheduling.
        let pending_key = StateKey::new(namespace, tenant, KeyKind::PendingChains, chain_id);
        self.state.remove_chain_ready_index(&pending_key).await?;

        // Check if chain is still active (running or paused on a wait).
        if !chain_state.status.is_active() {
            guard
                .release()
                .await
                .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
            return Ok(());
        }

        // Check timeout.
        if let Some(expires_at) = chain_state.expires_at
            && self.clock.now() >= expires_at
            && chain_state.status != ChainStatus::WaitingProvider
        {
            // Stop the work, not just the chain: a parked worker task must
            // not execute after the chain has timed out.
            if let Some(WaitState::Worker { task_id, .. }) = &chain_state.wait_state {
                let task_id = task_id.clone();
                let _ = self.cancel_worker_task(namespace, tenant, &task_id).await;
            }
            chain_state.status = ChainStatus::TimedOut;
            chain_state.wait_state = None;
            chain_state.updated_at = self.clock.now();
            self.persist_chain_state(&chain_key, &mut chain_state, self.completed_chain_ttl)
                .await?;
            self.cleanup_pending_chain(namespace, tenant, chain_id)
                .await?;
            self.metrics.increment_chains_failed();
            self.emit_chain_terminal_audit(&chain_state, "chain_timed_out")
                .await;
            self.emit_stream_event(StreamEvent {
                id: uuid::Uuid::now_v7().to_string(),
                timestamp: self.clock.now(),
                event_type: StreamEventType::ChainCompleted {
                    chain_id: chain_id.to_string(),
                    status: "timed_out".to_string(),
                    execution_path: chain_state.execution_path.clone(),
                },
                namespace: namespace.to_string(),
                tenant: tenant.to_string(),
                action_type: Some(chain_state.chain_name.clone()),
                action_id: Some(chain_state.origin_action.id.to_string()),
            });
            guard
                .release()
                .await
                .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
            warn!(chain_id = %chain_id, "chain timed out");
            return Ok(());
        }

        // Resolve the definition pinned at execution start (pinned store /
        // legacy embedded snapshot / pre-pinning registry fallback) so that
        // editing a chain never changes in-flight executions.
        let chain_config = if self.provider_execution.requires_authority() {
            let boundary = self
                .chain_execution
                .as_ref()
                .ok_or_else(|| GatewayError::ChainError("chain authority unavailable".into()))?;
            let job_id = uuid::Uuid::parse_str(chain_id)
                .map_err(|_| GatewayError::ChainError("invalid chain identity".into()))?;
            let job = boundary
                .recover_job(namespace, tenant, job_id)
                .await
                .map_err(|_| {
                    GatewayError::ChainError("chain lacks admitted durable provenance".into())
                })?;
            if job.root_definition().name != chain_state.chain_name
                || acteon_executor::governed::governed_provider_input_digest(job.origin()).ok()
                    != acteon_executor::governed::governed_provider_input_digest(
                        &chain_state.origin_action,
                    )
                    .ok()
            {
                return Err(GatewayError::ChainError(
                    "chain work differs from admitted provenance".into(),
                ));
            }
            job.root_definition().clone()
        } else {
            self.execution_config(&chain_state).await?.ok_or_else(|| {
                GatewayError::ChainError(format!(
                    "chain configuration not found: {}",
                    chain_state.chain_name
                ))
            })?
        };

        // Compute the step index map from the effective (pinned) config —
        // the registry cache may reflect a newer definition version.
        let step_index_map = chain_config.step_index_map();

        let step_idx = chain_state.current_step;

        // Defensive bounds check. A chain definition can be replaced
        // mid-flight (`PUT /v1/chains`) with FEWER steps than an in-flight
        // chain has already advanced past — the no-back-compat policy allows
        // shrinking a definition. The persisted `current_step` would then index
        // the freshly-loaded (shrunk) `chain_config.steps` out of bounds and
        // panic the background advancer. Fail the chain closed instead, in the
        // same shape as the timeout terminal path above.
        // A definition edited mid-flight can leave `step_idx` (the persisted
        // `current_step`) inconsistent with the freshly-loaded config (shrunk →
        // out of bounds on `chain_config.steps`) OR with the chain's own
        // per-step vectors (grown → out of bounds on `step_results` /
        // `step_attempts` / `step_history`, which are sized to the chain's
        // ORIGINAL length). Either way, fail the chain closed instead of
        // panicking the background advancer.
        if step_idx >= chain_config.steps.len() || step_idx >= chain_state.step_results.len() {
            chain_state.status = ChainStatus::Failed;
            chain_state.terminal_outcome = Some("chain_definition_changed".to_owned());
            chain_state.updated_at = self.clock.now();
            self.persist_chain_state(&chain_key, &mut chain_state, self.completed_chain_ttl)
                .await?;
            self.cleanup_pending_chain(namespace, tenant, chain_id)
                .await?;
            self.metrics.increment_chains_failed();
            self.emit_chain_terminal_audit(&chain_state, "chain_definition_changed")
                .await;
            self.emit_stream_event(StreamEvent {
                id: uuid::Uuid::now_v7().to_string(),
                timestamp: self.clock.now(),
                event_type: StreamEventType::ChainCompleted {
                    chain_id: chain_id.to_string(),
                    status: "failed".to_string(),
                    execution_path: chain_state.execution_path.clone(),
                },
                namespace: namespace.to_string(),
                tenant: tenant.to_string(),
                action_type: Some(chain_state.chain_name.clone()),
                action_id: Some(chain_state.origin_action.id.to_string()),
            });
            guard
                .release()
                .await
                .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
            warn!(
                chain_id = %chain_id,
                chain_name = %chain_state.chain_name,
                step_idx,
                steps = chain_config.steps.len(),
                step_results = chain_state.step_results.len(),
                "chain definition changed incompatibly with the in-flight step index; failing the chain"
            );
            return Ok(());
        }

        let step_config = &chain_config.steps[step_idx];

        // Exhaustive step-kind dispatch. The wait-style kinds park or resume
        // the chain and return; only `Provider` falls through to the
        // synthetic-action dispatch below the match.
        match step_config.kind() {
            // --- Durable timer step handling ---
            StepKind::Timer(timer_cfg) => {
                let now = self.clock.now();
                let wait = chain_state.wait_state.clone();
                match wait {
                    Some(WaitState::Timer {
                        step_index,
                        fire_at,
                    }) if step_index == step_idx => {
                        if now >= fire_at {
                            chain_state.wait_state = None;
                            chain_state.status = ChainStatus::Running;
                            self.append_execution_history(
                                namespace,
                                tenant,
                                chain_id,
                                ExecutionEventType::TimerFired {
                                    step_name: step_config.name.clone(),
                                },
                                None,
                            )
                            .await;
                            let step_result = StepResult::new(
                                step_config.name.clone(),
                                true,
                                Some(serde_json::json!({ "fired_at": now.to_rfc3339() })),
                                None,
                                now,
                            );
                            self.complete_wait_step(
                                namespace,
                                tenant,
                                chain_id,
                                &chain_key,
                                &pending_key,
                                &chain_config,
                                &mut chain_state,
                                step_idx,
                                step_config,
                                step_result,
                                &step_index_map,
                                "chain_step_completed",
                            )
                            .await?;
                        } else {
                            // Spurious wake — re-arm at the fire time (or the
                            // chain deadline, whichever is first).
                            if let Some(wake) =
                                Self::park_wake_at_ms(Some(fire_at), chain_state.expires_at)
                            {
                                self.state.index_chain_ready(&pending_key, wake).await?;
                            }
                        }
                    }
                    _ => {
                        #[allow(clippy::cast_possible_wrap)]
                        let fire_at = timer_cfg.until.unwrap_or_else(|| {
                            now + chrono::Duration::seconds(
                                timer_cfg.duration_seconds.unwrap_or(0) as i64
                            )
                        });
                        chain_state.wait_state = Some(WaitState::Timer {
                            step_index: step_idx,
                            fire_at,
                        });
                        chain_state.status = ChainStatus::WaitingTimer;
                        chain_state.updated_at = now;
                        self.persist_chain_state(&chain_key, &mut chain_state, None)
                            .await?;
                        self.append_execution_history(
                            namespace,
                            tenant,
                            chain_id,
                            ExecutionEventType::TimerStarted {
                                step_name: step_config.name.clone(),
                                fire_at,
                            },
                            None,
                        )
                        .await;
                        if let Some(wake) =
                            Self::park_wake_at_ms(Some(fire_at), chain_state.expires_at)
                        {
                            self.state.index_chain_ready(&pending_key, wake).await?;
                        }
                        debug!(
                            chain_id = %chain_id,
                            step = %step_config.name,
                            %fire_at,
                            "durable timer started"
                        );
                    }
                }
                guard
                    .release()
                    .await
                    .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
                return Ok(());
            }

            // --- Wait-for-signal step handling ---
            StepKind::Signal(signal_cfg) => {
                let now = self.clock.now();

                // Consume a buffered signal if one has already been delivered
                // (whether the chain was waiting or the signal arrived early).
                if let Some(payload) = self
                    .peek_buffered_signal(namespace, tenant, chain_id, &signal_cfg.signal_name)
                    .await?
                {
                    chain_state.wait_state = None;
                    chain_state.status = ChainStatus::Running;
                    let step_result =
                        StepResult::new(step_config.name.clone(), true, Some(payload), None, now);
                    self.complete_wait_step(
                        namespace,
                        tenant,
                        chain_id,
                        &chain_key,
                        &pending_key,
                        &chain_config,
                        &mut chain_state,
                        step_idx,
                        step_config,
                        step_result,
                        &step_index_map,
                        "chain_step_completed",
                    )
                    .await?;
                    // Pop only after the consuming chain state is persisted; a
                    // crash in between re-delivers the signal (at-least-once)
                    // instead of losing it.
                    self.pop_buffered_signal(namespace, tenant, chain_id, &signal_cfg.signal_name)
                        .await;
                    guard
                        .release()
                        .await
                        .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
                    return Ok(());
                }

                let wait = chain_state.wait_state.clone();
                match wait {
                    Some(WaitState::Signal {
                        step_index,
                        signal_name,
                        timeout_at,
                        on_timeout,
                    }) if step_index == step_idx => {
                        if timeout_at.is_some_and(|t| now >= t) {
                            chain_state.wait_state = None;
                            self.append_execution_history(
                                namespace,
                                tenant,
                                chain_id,
                                ExecutionEventType::SignalTimedOut {
                                    step_name: step_config.name.clone(),
                                    signal_name: signal_name.clone(),
                                },
                                None,
                            )
                            .await;
                            let step_result = StepResult::new(
                                step_config.name.clone(),
                                false,
                                None,
                                Some(format!("signal wait timed out: {signal_name}")),
                                now,
                            );
                            let timeout_target = on_timeout
                                .as_deref()
                                .and_then(|t| step_index_map.get(t).copied());
                            if let Some(target) = timeout_target {
                                // Jump to the configured timeout step.
                                chain_state.step_results[step_idx] = Some(step_result.clone());
                                chain_state.status = ChainStatus::Running;
                                chain_state.current_step = target;
                                chain_state.updated_at = now;
                                chain_state
                                    .execution_path
                                    .push(chain_config.steps[target].name.clone());
                                self.persist_chain_state(&chain_key, &mut chain_state, None)
                                    .await?;
                                let ready_at =
                                    chain_config.steps[target].delay_seconds.map_or(0, |d| {
                                        now.timestamp_millis() + (d.cast_signed() * 1000)
                                    });
                                self.state.index_chain_ready(&pending_key, ready_at).await?;
                                self.emit_chain_step_audit(
                                    &chain_state,
                                    step_config,
                                    step_idx,
                                    "chain_step_timed_out",
                                    &step_result,
                                    Duration::ZERO,
                                    None,
                                )
                                .await;
                            } else {
                                chain_state.status = ChainStatus::Running;
                                self.fail_wait_step(
                                    namespace,
                                    tenant,
                                    chain_id,
                                    &chain_key,
                                    &pending_key,
                                    &chain_config,
                                    &mut chain_state,
                                    step_idx,
                                    step_config,
                                    step_result,
                                    &step_index_map,
                                )
                                .await?;
                            }
                        } else if let Some(wake) =
                            Self::park_wake_at_ms(timeout_at, chain_state.expires_at)
                        {
                            // Spurious wake — re-arm at the timeout / deadline.
                            self.state.index_chain_ready(&pending_key, wake).await?;
                        }
                    }
                    _ => {
                        #[allow(clippy::cast_possible_wrap)]
                        let timeout_at = signal_cfg
                            .timeout_seconds
                            .map(|s| now + chrono::Duration::seconds(s as i64));
                        chain_state.wait_state = Some(WaitState::Signal {
                            step_index: step_idx,
                            signal_name: signal_cfg.signal_name.clone(),
                            timeout_at,
                            on_timeout: signal_cfg.on_timeout.clone(),
                        });
                        chain_state.status = ChainStatus::WaitingSignal;
                        chain_state.updated_at = now;
                        self.persist_chain_state(&chain_key, &mut chain_state, None)
                            .await?;
                        self.append_execution_history(
                            namespace,
                            tenant,
                            chain_id,
                            ExecutionEventType::SignalAwaited {
                                step_name: step_config.name.clone(),
                                signal_name: signal_cfg.signal_name.clone(),
                                timeout_at,
                            },
                            None,
                        )
                        .await;
                        if let Some(wake) =
                            Self::park_wake_at_ms(timeout_at, chain_state.expires_at)
                        {
                            self.state.index_chain_ready(&pending_key, wake).await?;
                        }
                        debug!(
                            chain_id = %chain_id,
                            step = %step_config.name,
                            signal = %signal_cfg.signal_name,
                            "chain waiting for signal"
                        );
                    }
                }
                guard
                    .release()
                    .await
                    .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
                return Ok(());
            }

            // --- Worker-queue step handling ---
            StepKind::Worker(worker_cfg) => {
                let now = self.clock.now();
                let action_type = worker_cfg
                    .action_type
                    .clone()
                    .unwrap_or_else(|| step_config.name.clone());
                let wait = chain_state.wait_state.clone();
                match wait {
                    Some(WaitState::Worker {
                        step_index,
                        task_id,
                        timeout_at,
                        ..
                    }) if step_index == step_idx => {
                        // If the task already settled but the resume hook was
                        // lost (crash between settle and resume), self-heal here.
                        let task = self.get_worker_task(namespace, tenant, &task_id).await?;
                        match task {
                            Some(task)
                                if task.status == acteon_core::WorkerTaskStatus::Completed =>
                            {
                                // Mirror the resume hook's history event so the
                                // timeline is identical whichever path resumed.
                                self.append_execution_history(
                                    namespace,
                                    tenant,
                                    chain_id,
                                    ExecutionEventType::TaskCompleted {
                                        step_name: step_config.name.clone(),
                                        task_id: task.task_id.clone(),
                                        attempt: task.attempt,
                                    },
                                    None,
                                )
                                .await;
                                chain_state.wait_state = None;
                                chain_state.status = ChainStatus::Running;
                                let step_result = StepResult::new(
                                    step_config.name.clone(),
                                    true,
                                    Some(task.result.clone().unwrap_or_default()),
                                    None,
                                    now,
                                );
                                self.complete_wait_step(
                                    namespace,
                                    tenant,
                                    chain_id,
                                    &chain_key,
                                    &pending_key,
                                    &chain_config,
                                    &mut chain_state,
                                    step_idx,
                                    step_config,
                                    step_result,
                                    &step_index_map,
                                    "chain_step_completed",
                                )
                                .await?;
                            }
                            Some(task)
                                if task.status == acteon_core::WorkerTaskStatus::Failed
                                    || task.status == acteon_core::WorkerTaskStatus::Cancelled =>
                            {
                                self.append_execution_history(
                                    namespace,
                                    tenant,
                                    chain_id,
                                    ExecutionEventType::TaskFailed {
                                        step_name: step_config.name.clone(),
                                        task_id: task.task_id.clone(),
                                        attempt: task.attempt,
                                        error: task.error.clone().unwrap_or_default(),
                                    },
                                    None,
                                )
                                .await;
                                chain_state.wait_state = None;
                                chain_state.status = ChainStatus::Running;
                                let step_result = StepResult::new(
                                    step_config.name.clone(),
                                    false,
                                    None,
                                    Some(task.error.clone().unwrap_or_else(|| {
                                        format!("worker task {:?}", task.status)
                                    })),
                                    now,
                                );
                                self.fail_wait_step(
                                    namespace,
                                    tenant,
                                    chain_id,
                                    &chain_key,
                                    &pending_key,
                                    &chain_config,
                                    &mut chain_state,
                                    step_idx,
                                    step_config,
                                    step_result,
                                    &step_index_map,
                                )
                                .await?;
                            }
                            _ if timeout_at.is_some_and(|t| now >= t) => {
                                // Worker-step timeout: cancel the task and fail
                                // the step per its failure policy.
                                let _ = self.cancel_worker_task(namespace, tenant, &task_id).await;
                                chain_state.wait_state = None;
                                chain_state.status = ChainStatus::Running;
                                self.append_execution_history(
                                    namespace,
                                    tenant,
                                    chain_id,
                                    ExecutionEventType::TaskFailed {
                                        step_name: step_config.name.clone(),
                                        task_id: task_id.clone(),
                                        attempt: 0,
                                        error: "worker step timed out".into(),
                                    },
                                    None,
                                )
                                .await;
                                let step_result = StepResult::new(
                                    step_config.name.clone(),
                                    false,
                                    None,
                                    Some("worker step timed out".into()),
                                    now,
                                );
                                self.fail_wait_step(
                                    namespace,
                                    tenant,
                                    chain_id,
                                    &chain_key,
                                    &pending_key,
                                    &chain_config,
                                    &mut chain_state,
                                    step_idx,
                                    step_config,
                                    step_result,
                                    &step_index_map,
                                )
                                .await?;
                            }
                            _ => {
                                // Still pending/leased — re-arm the timeout /
                                // chain deadline, if any; completion wakes the
                                // chain.
                                if let Some(wake) =
                                    Self::park_wake_at_ms(timeout_at, chain_state.expires_at)
                                {
                                    self.state.index_chain_ready(&pending_key, wake).await?;
                                }
                            }
                        }
                    }
                    _ => {
                        // A task is persisted before the parent can record its
                        // wait. If that parent write was interrupted, adopt the
                        // authoritative task instead of enqueuing a second
                        // external delivery for the same chain step.
                        if let Some(task) = self
                            .find_worker_task_for_chain_step(
                                &crate::task_queue::ChainWorkerTaskIdentity {
                                    namespace,
                                    tenant,
                                    chain_id,
                                    step_index: step_idx,
                                    step_name: &step_config.name,
                                    queue: &worker_cfg.queue,
                                    action_type: &action_type,
                                    admitted_after: chain_state.updated_at,
                                },
                            )
                            .await?
                        {
                            let task_id = task.task_id.clone();
                            #[allow(clippy::cast_possible_wrap)]
                            let timeout_at = worker_cfg.timeout_seconds.map(|seconds| {
                                task.created_at + chrono::Duration::seconds(seconds as i64)
                            });
                            chain_state.wait_state = Some(WaitState::Worker {
                                step_index: step_idx,
                                task_id: task.task_id.clone(),
                                queue: worker_cfg.queue.clone(),
                                timeout_at,
                            });
                            chain_state.status = ChainStatus::WaitingWorker;
                            chain_state.updated_at = now;
                            self.persist_chain_state(&chain_key, &mut chain_state, None)
                                .await?;
                            self.append_execution_history(
                                namespace,
                                tenant,
                                chain_id,
                                ExecutionEventType::TaskEnqueued {
                                    step_name: step_config.name.clone(),
                                    task_id: task_id.clone(),
                                    queue: worker_cfg.queue.clone(),
                                },
                                None,
                            )
                            .await;
                            let wake = (!task.status.is_active())
                                .then_some(now.timestamp_millis())
                                .or_else(|| {
                                    Self::park_wake_at_ms(timeout_at, chain_state.expires_at)
                                });
                            if let Some(wake) = wake {
                                self.state.index_chain_ready(&pending_key, wake).await?;
                            }
                            debug!(
                                chain_id = %chain_id,
                                %task_id,
                                step = %step_config.name,
                                "adopted interrupted worker-task admission"
                            );
                            guard
                                .release()
                                .await
                                .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
                            return Ok(());
                        }

                        // First arrival: enqueue the task and pause the chain.
                        let payload = crate::chain::resolve_template(
                            &step_config.payload_template,
                            &chain_state.origin_action,
                            &chain_state.step_results,
                            &chain_config.steps,
                            chain_id,
                            step_idx,
                            &chain_state.execution_path,
                            &chain_state.parallel_sub_results,
                        );
                        let task = acteon_core::WorkerTask::new_at(
                            namespace,
                            tenant,
                            &worker_cfg.queue,
                            action_type,
                            payload,
                            self.clock.now(),
                        )
                        .with_max_attempts(
                            worker_cfg
                                .max_attempts
                                .unwrap_or(acteon_core::DEFAULT_TASK_MAX_ATTEMPTS),
                        )
                        .for_chain_step(
                            chain_id,
                            step_idx,
                            &step_config.name,
                        );
                        let task_id = task.task_id.clone();
                        self.enqueue_worker_task(task).await?;

                        #[allow(clippy::cast_possible_wrap)]
                        let timeout_at = worker_cfg
                            .timeout_seconds
                            .map(|s| now + chrono::Duration::seconds(s as i64));
                        chain_state.wait_state = Some(WaitState::Worker {
                            step_index: step_idx,
                            task_id: task_id.clone(),
                            queue: worker_cfg.queue.clone(),
                            timeout_at,
                        });
                        chain_state.status = ChainStatus::WaitingWorker;
                        chain_state.updated_at = now;
                        self.persist_chain_state(&chain_key, &mut chain_state, None)
                            .await?;
                        self.append_execution_history(
                            namespace,
                            tenant,
                            chain_id,
                            ExecutionEventType::TaskEnqueued {
                                step_name: step_config.name.clone(),
                                task_id,
                                queue: worker_cfg.queue.clone(),
                            },
                            None,
                        )
                        .await;
                        if let Some(wake) =
                            Self::park_wake_at_ms(timeout_at, chain_state.expires_at)
                        {
                            self.state.index_chain_ready(&pending_key, wake).await?;
                        }
                        debug!(
                            chain_id = %chain_id,
                            step = %step_config.name,
                            queue = %worker_cfg.queue,
                            "worker task enqueued; chain waiting"
                        );
                    }
                }
                guard
                    .release()
                    .await
                    .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
                return Ok(());
            }

            // --- Sub-chain step handling ---
            StepKind::SubChain(sub_chain_name) => {
                // Look for an existing child chain for this step.
                let existing_child = self
                    .find_child_chain_for_step(&chain_state, sub_chain_name, step_idx)
                    .await?;

                match existing_child {
                    None => {
                        // No child chain yet — start one.
                        let child_id = self
                            .start_sub_chain(&mut chain_state, step_idx, sub_chain_name)
                            .await?;

                        chain_state.status = ChainStatus::WaitingSubChain;
                        chain_state.updated_at = self.clock.now();
                        self.persist_chain_state(&chain_key, &mut chain_state, None)
                            .await?;

                        // Re-index to poll again in 5 seconds.
                        let ready_at = self.clock.now().timestamp_millis() + 5000;
                        self.state.index_chain_ready(&pending_key, ready_at).await?;

                        debug!(
                            chain_id = %chain_id,
                            child_chain_id = %child_id,
                            sub_chain = %sub_chain_name,
                            "sub-chain started, parent waiting"
                        );

                        guard
                            .release()
                            .await
                            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
                        return Ok(());
                    }
                    Some(child_state) => {
                        // The child primary row records the parent relation.
                        // A crash after that row but before the parent CAS
                        // leaves this redundant link absent; preserve the
                        // discovered child when the parent is next persisted.
                        if !chain_state.child_chain_ids.contains(&child_state.chain_id) {
                            chain_state
                                .child_chain_ids
                                .push(child_state.chain_id.clone());
                        }
                        match child_state.status {
                            ChainStatus::Completed => {
                                // Sub-chain completed — extract result and continue.
                                let step_result =
                                    self.extract_sub_chain_result(sub_chain_name, &child_state);
                                chain_state.step_results[step_idx] = Some(step_result.clone());
                                chain_state.status = ChainStatus::Running;
                                chain_state.updated_at = self.clock.now();

                                let next_step_idx = Self::resolve_next_step(
                                    &chain_config,
                                    step_idx,
                                    &step_result,
                                    &step_index_map,
                                );

                                if let Some(next_idx) = next_step_idx {
                                    chain_state.current_step = next_idx;
                                    chain_state
                                        .execution_path
                                        .push(chain_config.steps[next_idx].name.clone());
                                    self.persist_chain_state(&chain_key, &mut chain_state, None)
                                        .await?;
                                    let ready_at =
                                        chain_config.steps[next_idx].delay_seconds.map_or(0, |d| {
                                            self.clock.now().timestamp_millis()
                                                + (d.cast_signed() * 1000)
                                        });
                                    self.state.index_chain_ready(&pending_key, ready_at).await?;
                                } else {
                                    chain_state.status = ChainStatus::Completed;
                                    self.persist_chain_state(
                                        &chain_key,
                                        &mut chain_state,
                                        self.completed_chain_ttl,
                                    )
                                    .await?;
                                    self.cleanup_pending_chain(namespace, tenant, chain_id)
                                        .await?;
                                    self.metrics.increment_chains_completed();
                                    self.emit_chain_terminal_audit(&chain_state, "chain_completed")
                                        .await;
                                    info!(chain_id = %chain_id, "chain completed successfully");
                                }

                                guard
                                    .release()
                                    .await
                                    .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
                                return Ok(());
                            }
                            ChainStatus::Failed
                            | ChainStatus::TimedOut
                            | ChainStatus::Cancelled => {
                                // Sub-chain failed — apply step on_failure policy.
                                let error_msg = format!(
                                    "sub-chain `{sub_chain_name}` {:?}",
                                    child_state.status
                                );
                                let step_result = StepResult {
                                    step_name: format!("sub_chain:{sub_chain_name}"),
                                    success: false,
                                    response_body: None,
                                    error: Some(error_msg.clone()),
                                    completed_at: self.clock.now(),
                                    attempt: None,
                                    started_at: None,
                                };
                                chain_state.step_results[step_idx] = Some(step_result.clone());
                                chain_state.status = ChainStatus::Running;

                                let step_policy = step_config
                                    .on_failure
                                    .as_ref()
                                    .unwrap_or(&acteon_core::chain::StepFailurePolicy::Abort);

                                match step_policy {
                                    acteon_core::chain::StepFailurePolicy::Abort => {
                                        chain_state.status = ChainStatus::Failed;
                                        chain_state.updated_at = self.clock.now();
                                        self.persist_chain_state(
                                            &chain_key,
                                            &mut chain_state,
                                            self.completed_chain_ttl,
                                        )
                                        .await?;
                                        self.cleanup_pending_chain(namespace, tenant, chain_id)
                                            .await?;
                                        self.metrics.increment_chains_failed();
                                        self.emit_chain_terminal_audit(
                                            &chain_state,
                                            "chain_failed",
                                        )
                                        .await;
                                        warn!(
                                            chain_id = %chain_id,
                                            sub_chain = %sub_chain_name,
                                            "sub-chain failed, aborting parent chain"
                                        );
                                    }
                                    acteon_core::chain::StepFailurePolicy::Skip => {
                                        let next_step_idx = Self::resolve_next_step(
                                            &chain_config,
                                            step_idx,
                                            &step_result,
                                            &step_index_map,
                                        );
                                        if let Some(next_idx) = next_step_idx {
                                            chain_state.current_step = next_idx;
                                            chain_state.updated_at = self.clock.now();
                                            chain_state
                                                .execution_path
                                                .push(chain_config.steps[next_idx].name.clone());
                                            self.persist_chain_state(
                                                &chain_key,
                                                &mut chain_state,
                                                None,
                                            )
                                            .await?;
                                            let ready_at = chain_config.steps[next_idx]
                                                .delay_seconds
                                                .map_or(0, |d| {
                                                    self.clock.now().timestamp_millis()
                                                        + (d.cast_signed() * 1000)
                                                });
                                            self.state
                                                .index_chain_ready(&pending_key, ready_at)
                                                .await?;
                                        } else {
                                            chain_state.status = ChainStatus::Completed;
                                            chain_state.updated_at = self.clock.now();
                                            self.persist_chain_state(
                                                &chain_key,
                                                &mut chain_state,
                                                self.completed_chain_ttl,
                                            )
                                            .await?;
                                            self.cleanup_pending_chain(namespace, tenant, chain_id)
                                                .await?;
                                            self.metrics.increment_chains_completed();
                                            self.emit_chain_terminal_audit(
                                                &chain_state,
                                                "chain_completed",
                                            )
                                            .await;
                                        }
                                    }
                                    acteon_core::chain::StepFailurePolicy::Dlq => {
                                        chain_state.status = ChainStatus::Failed;
                                        chain_state.updated_at = self.clock.now();
                                        self.persist_chain_state(
                                            &chain_key,
                                            &mut chain_state,
                                            self.completed_chain_ttl,
                                        )
                                        .await?;
                                        self.cleanup_pending_chain(namespace, tenant, chain_id)
                                            .await?;
                                        self.metrics.increment_chains_failed();
                                        self.emit_chain_terminal_audit(
                                            &chain_state,
                                            "chain_failed",
                                        )
                                        .await;
                                    }
                                }

                                guard
                                    .release()
                                    .await
                                    .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
                                return Ok(());
                            }
                            ChainStatus::Running
                            | ChainStatus::WaitingSubChain
                            | ChainStatus::WaitingParallel
                            | ChainStatus::WaitingTimer
                            | ChainStatus::WaitingSignal
                            | ChainStatus::WaitingWorker
                            | ChainStatus::WaitingProvider => {
                                // Still running — re-schedule poll in 5 seconds.
                                chain_state.status = ChainStatus::WaitingSubChain;
                                chain_state.updated_at = self.clock.now();
                                self.persist_chain_state(&chain_key, &mut chain_state, None)
                                    .await?;
                                let ready_at = self.clock.now().timestamp_millis() + 5000;
                                self.state.index_chain_ready(&pending_key, ready_at).await?;

                                guard
                                    .release()
                                    .await
                                    .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
                                return Ok(());
                            }
                        }
                    }
                }
            }

            // --- Parallel step handling ---
            StepKind::Parallel(_) => {
                return self
                    .advance_chain_parallel(
                        namespace,
                        tenant,
                        chain_id,
                        &chain_key,
                        &pending_key,
                        step_idx,
                        step_config,
                        &chain_config,
                        &mut chain_state,
                        &step_index_map,
                        guard,
                    )
                    .await;
            }

            // Provider and full-pipeline dispatch steps fall through to the
            // action construction below.
            StepKind::Provider | StepKind::Dispatch(_) => {}
        }

        let dispatch_config = match step_config.kind() {
            StepKind::Dispatch(config) => Some(config),
            _ => None,
        };

        // Resolve the payload template.
        let payload = crate::chain::resolve_template(
            &step_config.payload_template,
            &chain_state.origin_action,
            &chain_state.step_results,
            &chain_config.steps,
            chain_id,
            step_idx,
            &chain_state.execution_path,
            &chain_state.parallel_sub_results,
        );

        // Use step name + attempt number in the claim key to handle both
        // branching chains and retries.
        let retained_attempt = match &chain_state.wait_state {
            Some(WaitState::Provider {
                step_index,
                attempt,
                ..
            }) if *step_index == step_idx => Some(*attempt),
            _ => None,
        };
        let next_attempt = retained_attempt.unwrap_or_else(|| {
            chain_state
                .step_attempts
                .get(step_idx)
                .copied()
                .unwrap_or(0)
                + 1
        });

        // Build the synthetic action. A provider step executes it directly;
        // a dispatch step sends it back through the full gateway pipeline.
        let (provider, action_type) = dispatch_config.map_or_else(
            || {
                (
                    step_config.provider.as_str(),
                    step_config.action_type.as_str(),
                )
            },
            |config| (config.provider.as_str(), config.action_type.as_str()),
        );
        let mut step_action = Action::new(namespace, tenant, provider, action_type, payload);
        let mut dispatch_preflight_error = None;

        if let Some(config) = dispatch_config {
            let stable_identity = format!(
                "{namespace}\0{tenant}\0{chain_id}\0{}\0{next_attempt}",
                step_config.name
            );
            step_action.id = ActionId::new(format!(
                "chain-dispatch-{}",
                uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL, stable_identity.as_bytes())
            ));
            if config.inherit_metadata {
                step_action.metadata = chain_state.origin_action.metadata.clone();
            }
            step_action
                .trace_context
                .clone_from(&chain_state.origin_action.trace_context);
            if let Some(ancestry) = chain_state
                .origin_action
                .metadata
                .labels
                .get(CHAIN_ANCESTRY_LABEL)
            {
                step_action
                    .metadata
                    .labels
                    .insert(CHAIN_ANCESTRY_LABEL.to_owned(), ancestry.clone());
            }
            if let Some(root_action_id) = chain_state
                .origin_action
                .metadata
                .labels
                .get(CHAIN_ROOT_ACTION_LABEL)
            {
                step_action
                    .metadata
                    .labels
                    .insert(CHAIN_ROOT_ACTION_LABEL.to_owned(), root_action_id.clone());
            }
            step_action
                .metadata
                .labels
                .insert(CHAIN_PARENT_ID_LABEL.to_owned(), chain_id.to_owned());
            step_action
                .metadata
                .labels
                .insert(CHAIN_PARENT_STEP_LABEL.to_owned(), step_idx.to_string());
            step_action
                .metadata
                .labels
                .entry(CHAIN_ROOT_ACTION_LABEL.to_owned())
                .or_insert_with(|| chain_state.origin_action.id.to_string());

            step_action.dedup_key = if let Some(template) = &config.dedup_key {
                let resolved = crate::chain::resolve_template(
                    &serde_json::Value::String(template.clone()),
                    &chain_state.origin_action,
                    &chain_state.step_results,
                    &chain_config.steps,
                    chain_id,
                    step_idx,
                    &chain_state.execution_path,
                    &chain_state.parallel_sub_results,
                );
                match resolved {
                    serde_json::Value::String(value) if !value.trim().is_empty() => Some(value),
                    _ => {
                        dispatch_preflight_error = Some(chain_dispatch_failure(
                            "invalid_dedup_key",
                            "dispatch dedup_key template must resolve to a non-empty string"
                                .to_owned(),
                            false,
                        ));
                        None
                    }
                }
            } else {
                Some(format!(
                    "chain-dispatch:{chain_id}:{}:a{next_attempt}",
                    step_config.name
                ))
            };
        }
        self.sign_server_action(&mut step_action);

        // Idempotency: ensure this step is not executed twice.
        let step_dedup_key = StateKey::new(
            namespace,
            tenant,
            KeyKind::Dedup,
            format!("chain-step:{chain_id}:{}:a{next_attempt}", step_config.name),
        );
        let dedup_ttl = chain_state.expires_at.map_or(
            Duration::from_secs(86400), // 24h default
            |ea| {
                let remaining = ea - self.clock.now();
                Duration::from_secs(remaining.num_seconds().max(1).cast_unsigned())
            },
        );
        let is_new = self
            .state
            .check_and_set(&step_dedup_key, "dispatched", Some(dedup_ttl))
            .await?;

        if !is_new && !self.provider_execution.requires_authority() {
            // Step was previously dispatched. Reload chain state to check progress.
            let already_advanced = if let Some(json) = self.state.get(&chain_key).await? {
                serde_json::from_str::<ChainState>(&json).is_ok_and(|fresh| {
                    // For branching chains, check if the step result is already
                    // recorded. For linear chains, the index check is sufficient.
                    fresh.step_results[step_idx].is_some() || fresh.current_step != step_idx
                })
            } else {
                false
            };

            if already_advanced {
                // Result was persisted; skip gracefully.
                debug!(
                    chain_id = %chain_id,
                    step_idx = step_idx,
                    "step already completed, skipping"
                );
                guard
                    .release()
                    .await
                    .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
                return Ok(());
            }

            // Crash between execute and persist: mark as interrupted failure.
            warn!(
                chain_id = %chain_id,
                step_idx = step_idx,
                "step previously dispatched but not persisted, marking as failed"
            );
            chain_state.step_results[step_idx] = Some(StepResult {
                step_name: step_config.name.clone(),
                success: false,
                response_body: None,
                error: Some("step interrupted (duplicate dispatch detected)".to_string()),
                completed_at: self.clock.now(),
                attempt: None,
                started_at: None,
            });
            chain_state.status = ChainStatus::Failed;
            chain_state.updated_at = self.clock.now();
            self.persist_chain_state(&chain_key, &mut chain_state, self.completed_chain_ttl)
                .await?;
            self.cleanup_pending_chain(namespace, tenant, chain_id)
                .await?;
            self.metrics.increment_chains_failed();
            if let Some(ref sr) = chain_state.step_results[step_idx] {
                self.emit_chain_step_audit(
                    &chain_state,
                    step_config,
                    step_idx,
                    "chain_step_failed",
                    sr,
                    Duration::ZERO,
                    None,
                )
                .await;
            }
            self.emit_chain_terminal_audit(&chain_state, "chain_failed")
                .await;
            let _ = self.state.delete(&step_dedup_key).await;
            guard
                .release()
                .await
                .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
            return Ok(());
        }

        // Enforce tenant quota for direct provider steps so chains cannot
        // bypass limits. Full-pipeline dispatch steps perform this inside
        // `dispatch_inner`. Degrade outcomes swap the provider and
        // re-check so the fallback provider's own budget is also
        // enforced (matching the semantics in `dispatch_inner`).
        // The hop limit prevents a misconfigured chain of degrade
        // policies from looping indefinitely.
        if dispatch_config.is_none() {
            const MAX_QUOTA_DEGRADE_HOPS: usize = 3;
            let mut hops = 0usize;
            let mut blocked: Option<ActionOutcome> = None;
            loop {
                // Chain steps run asynchronously from the original
                // dispatch — the user-facing caller is not in scope,
                // so principal-scoped policies never match a chain
                // step. Tenant-wide and provider-scoped budgets are
                // still enforced normally.
                let quota_outcome = if hops == 0 {
                    self.check_quota(&step_action, None).await?
                } else {
                    // Fallback mode: only provider-scoped policies
                    // are re-evaluated so the generic tenant-wide
                    // budget is not double-charged on each degrade
                    // hop.
                    self.check_quota_fallback(&step_action, None).await?
                };
                let Some(quota_outcome) = quota_outcome else {
                    break;
                };
                match quota_outcome {
                    ActionOutcome::QuotaExceeded {
                        ref overage_behavior,
                        ..
                    } if overage_behavior.starts_with("degrade:")
                        && hops < MAX_QUOTA_DEGRADE_HOPS =>
                    {
                        if let Some(fallback) = overage_behavior.strip_prefix("degrade:") {
                            info!(
                                chain_id = %chain_id,
                                step = %step_config.name,
                                from = %step_action.provider,
                                to = %fallback,
                                "quota exceeded — degrading chain step to fallback provider"
                            );
                            step_action.provider = fallback.into();
                            hops += 1;
                            continue;
                        }
                        blocked = Some(quota_outcome);
                        break;
                    }
                    ActionOutcome::QuotaExceeded {
                        ref overage_behavior,
                        ..
                    } if overage_behavior == "block"
                        || overage_behavior.starts_with("degrade:") =>
                    {
                        // Block, or a degrade that exhausted the hop limit.
                        blocked = Some(quota_outcome);
                        break;
                    }
                    _ => {
                        // Warn / Notify already recorded by check_quota;
                        // proceed with execution on the current provider.
                        break;
                    }
                }
            }
            if let Some(_blocked) = blocked {
                let now = self.clock.now();
                chain_state.step_results[step_idx] = Some(StepResult {
                    step_name: step_config.name.clone(),
                    success: false,
                    response_body: None,
                    error: Some("quota exceeded — chain step blocked".to_string()),
                    completed_at: now,
                    attempt: None,
                    started_at: None,
                });
                chain_state.status = ChainStatus::Failed;
                chain_state.updated_at = now;
                self.persist_chain_state(&chain_key, &mut chain_state, self.completed_chain_ttl)
                    .await?;
                self.cleanup_pending_chain(namespace, tenant, chain_id)
                    .await?;
                self.metrics.increment_chains_failed();
                if let Some(ref sr) = chain_state.step_results[step_idx] {
                    self.emit_chain_step_audit(
                        &chain_state,
                        step_config,
                        step_idx,
                        "chain_step_quota_exceeded",
                        sr,
                        Duration::ZERO,
                        None,
                    )
                    .await;
                }
                self.emit_chain_terminal_audit(&chain_state, "chain_failed")
                    .await;
                let _ = self.state.delete(&step_dedup_key).await;
                guard
                    .release()
                    .await
                    .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
                return Ok(());
            }
        }

        let step_payload = step_action.payload.clone();

        // Increment attempt counter before execution (retry-aware).
        if retained_attempt.is_none() && step_idx < chain_state.step_attempts.len() {
            chain_state.step_attempts[step_idx] += 1;
        }

        let step_started_at = self.clock.now();

        // Compliance fail-closed (pre-execution intent record), mirroring the
        // single-dispatch step 3f. If the intent cannot be durably recorded we
        // abort before any side effect: drop the per-step dedup claim so the
        // retry re-claims, re-arm the chain in the ready index (it was removed
        // at the top of advance_chain, and the worker only re-drives via that
        // index — so without this the chain would be orphaned), release the
        // lock, and return. Nothing has executed, so a transient audit outage
        // is simply retried on a later tick.
        if dispatch_config.is_none()
            && let Err(e) = self
                .write_step_intent(&step_action, chain_id, chain_state.caller.as_ref())
                .await
        {
            warn!(
                error = %e,
                chain_id = %chain_id,
                step_idx,
                "chain step intent audit write failed — failing closed before execution"
            );
            let _ = self.state.delete(&step_dedup_key).await;
            let retry_at = (self.clock.now() + chrono::Duration::seconds(5)).timestamp_millis();
            let _ = self.state.index_chain_ready(&pending_key, retry_at).await;
            guard
                .release()
                .await
                .map_err(|le| GatewayError::LockFailed(le.to_string()))?;
            return Err(e);
        }

        let step_start = self.clock.monotonic();
        let outcome = if let Some(error) = dispatch_preflight_error {
            error
        } else if dispatch_config.is_some() {
            let action_id = step_action.id.to_string();
            let caller = chain_state.caller.clone();
            match Box::pin(self.dispatch_inner(
                step_action.clone(),
                caller.as_ref(),
                false,
                DispatchOrigin::Chain,
            ))
            .await
            {
                Ok(dispatched) => {
                    if let ActionOutcome::ChainStarted {
                        chain_id: child_chain_id,
                        ..
                    } = &dispatched
                    {
                        chain_state.child_chain_ids.push(child_chain_id.clone());
                    }
                    normalize_chain_dispatch_outcome(&action_id, dispatched)
                }
                Err(error) => {
                    warn!(
                        chain_id = %chain_id,
                        step = %step_config.name,
                        error = %error,
                        "chain dispatch step failed before producing an outcome"
                    );
                    let retryable = gateway_error_is_retryable(&error);
                    let message = match &error {
                        GatewayError::ChainError(_) => {
                            "chain dispatch rejected by ancestry or depth policy".to_owned()
                        }
                        _ => error.public_message(),
                    };
                    chain_dispatch_failure("dispatch_error", message, retryable)
                }
            }
        } else {
            self.execute_planned_chain_action(
                &chain_state,
                std::slice::from_ref(&step_config.name),
                next_attempt,
                &step_action,
            )
            .await
        };
        let step_duration = self.clock.monotonic().saturating_sub(step_start);
        let now = self.clock.now();

        if let ActionOutcome::ProviderPending(work) = &outcome {
            let next_poll_at = now + chrono::Duration::seconds(5);
            chain_state.status = ChainStatus::WaitingProvider;
            chain_state.wait_state = Some(WaitState::Provider {
                step_index: step_idx,
                attempt: next_attempt,
                pending: vec![acteon_core::chain::PendingProviderStep {
                    step_path: vec![step_config.name.clone()],
                    provider: step_config.provider.clone(),
                    work: work.clone(),
                }],
                next_poll_at,
            });
            chain_state.updated_at = now;
            self.persist_chain_state(&chain_key, &mut chain_state, None)
                .await?;
            self.state
                .index_chain_ready(&pending_key, next_poll_at.timestamp_millis())
                .await?;
            guard
                .release()
                .await
                .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
            return Ok(());
        }
        if retained_attempt.is_some() {
            chain_state.wait_state = None;
            chain_state.status = ChainStatus::Running;
        }

        let current_attempt = if step_idx < chain_state.step_attempts.len() {
            chain_state.step_attempts[step_idx]
        } else {
            1
        };

        match &outcome {
            ActionOutcome::Executed(resp) => {
                // Record successful attempt in history.
                if step_idx < chain_state.step_history.len() {
                    chain_state.step_history[step_idx].push(acteon_core::chain::StepAttempt {
                        attempt: current_attempt,
                        started_at: step_started_at,
                        completed_at: now,
                        success: true,
                        response_body: Some(resp.body.clone()),
                        error: None,
                        duration_ms: step_duration.as_millis().try_into().unwrap_or(u64::MAX),
                    });
                }

                let step_result = StepResult {
                    step_name: step_config.name.clone(),
                    success: true,
                    response_body: Some(resp.body.clone()),
                    error: None,
                    completed_at: now,
                    attempt: Some(current_attempt),
                    started_at: Some(step_started_at),
                };
                chain_state.step_results[step_idx] = Some(step_result.clone());

                // Determine next step using branch evaluation.
                let next_step_idx =
                    Self::resolve_next_step(&chain_config, step_idx, &step_result, &step_index_map);

                if let Some(next_idx) = next_step_idx {
                    // Advance to the next step (may be non-sequential for branching).
                    chain_state.current_step = next_idx;
                    chain_state.updated_at = now;
                    chain_state
                        .execution_path
                        .push(chain_config.steps[next_idx].name.clone());
                    self.persist_chain_state(&chain_key, &mut chain_state, None)
                        .await?;
                    let ready_at = chain_config.steps[next_idx]
                        .delay_seconds
                        .map_or(0, |d| now.timestamp_millis() + (d.cast_signed() * 1000));
                    self.state.index_chain_ready(&pending_key, ready_at).await?;
                    // step success, more steps
                    self.emit_chain_step_audit(
                        &chain_state,
                        step_config,
                        step_idx,
                        "chain_step_completed",
                        &step_result,
                        step_duration,
                        Some(&step_payload),
                    )
                    .await;
                    self.emit_stream_event(StreamEvent {
                        id: uuid::Uuid::now_v7().to_string(),
                        timestamp: self.clock.now(),
                        event_type: StreamEventType::ChainStepCompleted {
                            chain_id: chain_id.to_string(),
                            step_name: step_config.name.clone(),
                            step_index: step_idx,
                            success: true,
                            next_step: Some(chain_config.steps[next_idx].name.clone()),
                        },
                        namespace: namespace.to_string(),
                        tenant: tenant.to_string(),
                        action_type: Some(chain_step_action_type(step_config)),
                        action_id: Some(chain_state.origin_action.id.to_string()),
                    });
                } else {
                    // Chain completed successfully.
                    chain_state.status = ChainStatus::Completed;
                    chain_state.updated_at = now;
                    self.persist_chain_state(
                        &chain_key,
                        &mut chain_state,
                        self.completed_chain_ttl,
                    )
                    .await?;
                    self.cleanup_pending_chain(namespace, tenant, chain_id)
                        .await?;
                    self.metrics.increment_chains_completed();
                    // step success, chain completed
                    self.emit_chain_step_audit(
                        &chain_state,
                        step_config,
                        step_idx,
                        "chain_step_completed",
                        &step_result,
                        step_duration,
                        Some(&step_payload),
                    )
                    .await;
                    self.emit_chain_terminal_audit(&chain_state, "chain_completed")
                        .await;
                    self.emit_stream_event(StreamEvent {
                        id: uuid::Uuid::now_v7().to_string(),
                        timestamp: self.clock.now(),
                        event_type: StreamEventType::ChainStepCompleted {
                            chain_id: chain_id.to_string(),
                            step_name: step_config.name.clone(),
                            step_index: step_idx,
                            success: true,
                            next_step: None,
                        },
                        namespace: namespace.to_string(),
                        tenant: tenant.to_string(),
                        action_type: Some(chain_step_action_type(step_config)),
                        action_id: Some(chain_state.origin_action.id.to_string()),
                    });
                    self.emit_stream_event(StreamEvent {
                        id: uuid::Uuid::now_v7().to_string(),
                        timestamp: self.clock.now(),
                        event_type: StreamEventType::ChainCompleted {
                            chain_id: chain_id.to_string(),
                            status: "completed".to_string(),
                            execution_path: chain_state.execution_path.clone(),
                        },
                        namespace: namespace.to_string(),
                        tenant: tenant.to_string(),
                        action_type: Some(chain_state.chain_name.clone()),
                        action_id: Some(chain_state.origin_action.id.to_string()),
                    });
                    info!(chain_id = %chain_id, "chain completed successfully");
                }
            }
            ActionOutcome::Failed(err) => {
                let current_attempt = if step_idx < chain_state.step_attempts.len() {
                    chain_state.step_attempts[step_idx]
                } else {
                    1
                };

                // Record this attempt in step history.
                if step_idx < chain_state.step_history.len() {
                    chain_state.step_history[step_idx].push(acteon_core::chain::StepAttempt {
                        attempt: current_attempt,
                        started_at: step_started_at,
                        completed_at: now,
                        success: false,
                        response_body: None,
                        error: Some(err.message.clone()),
                        duration_ms: step_duration.as_millis().try_into().unwrap_or(u64::MAX),
                    });
                }

                // Check retry policy before applying on_failure.
                if let Some(ref retry_policy) = step_config.retry
                    && current_attempt <= retry_policy.max_retries
                    && err.retryable
                {
                    let delay_ms = retry_policy.compute_delay_ms(current_attempt);
                    info!(
                        chain_id = %chain_id,
                        step = %step_config.name,
                        attempt = current_attempt,
                        max_retries = retry_policy.max_retries,
                        delay_ms = delay_ms,
                        "step failed, scheduling retry"
                    );

                    // Clear dedup key so the retry can execute.
                    let dedup_key = StateKey::new(
                        namespace,
                        tenant,
                        KeyKind::Dedup,
                        format!(
                            "chain-step:{chain_id}:{}:a{current_attempt}",
                            step_config.name
                        ),
                    );
                    let _ = self.state.delete(&dedup_key).await;

                    // Don't record a final step_result yet — leave it as None for re-execution.
                    chain_state.step_results[step_idx] = None;
                    chain_state.updated_at = now;
                    self.persist_chain_state(&chain_key, &mut chain_state, None)
                        .await?;

                    let ready_at =
                        now.timestamp_millis() + i64::try_from(delay_ms).unwrap_or(i64::MAX);
                    self.state.index_chain_ready(&pending_key, ready_at).await?;

                    // Emit retry audit event.
                    let retry_result = StepResult {
                        step_name: step_config.name.clone(),
                        success: false,
                        response_body: None,
                        error: Some(err.message.clone()),
                        completed_at: now,
                        attempt: Some(current_attempt),
                        started_at: Some(step_started_at),
                    };
                    self.emit_chain_step_audit(
                        &chain_state,
                        step_config,
                        step_idx,
                        "chain_step_retrying",
                        &retry_result,
                        step_duration,
                        Some(&step_payload),
                    )
                    .await;

                    return Ok(());
                }

                let step_policy = step_config
                    .on_failure
                    .as_ref()
                    .unwrap_or(&acteon_core::chain::StepFailurePolicy::Abort);

                chain_state.step_results[step_idx] = Some(StepResult {
                    step_name: step_config.name.clone(),
                    success: false,
                    response_body: None,
                    error: Some(err.message.clone()),
                    completed_at: now,
                    attempt: Some(current_attempt),
                    started_at: Some(step_started_at),
                });

                match step_policy {
                    acteon_core::chain::StepFailurePolicy::Abort => {
                        chain_state.status = ChainStatus::Failed;
                        chain_state.updated_at = now;
                        self.persist_chain_state(
                            &chain_key,
                            &mut chain_state,
                            self.completed_chain_ttl,
                        )
                        .await?;
                        self.cleanup_pending_chain(namespace, tenant, chain_id)
                            .await?;
                        self.metrics.increment_chains_failed();
                        // #5: step failed, Abort
                        if let Some(ref sr) = chain_state.step_results[step_idx] {
                            self.emit_chain_step_audit(
                                &chain_state,
                                step_config,
                                step_idx,
                                "chain_step_failed",
                                sr,
                                step_duration,
                                Some(&step_payload),
                            )
                            .await;
                        }
                        self.emit_chain_terminal_audit(&chain_state, "chain_failed")
                            .await;
                        self.emit_stream_event(StreamEvent {
                            id: uuid::Uuid::now_v7().to_string(),
                            timestamp: self.clock.now(),
                            event_type: StreamEventType::ChainStepCompleted {
                                chain_id: chain_id.to_string(),
                                step_name: step_config.name.clone(),
                                step_index: step_idx,
                                success: false,
                                next_step: None,
                            },
                            namespace: namespace.to_string(),
                            tenant: tenant.to_string(),
                            action_type: Some(chain_step_action_type(step_config)),
                            action_id: Some(chain_state.origin_action.id.to_string()),
                        });
                        self.emit_stream_event(StreamEvent {
                            id: uuid::Uuid::now_v7().to_string(),
                            timestamp: self.clock.now(),
                            event_type: StreamEventType::ChainCompleted {
                                chain_id: chain_id.to_string(),
                                status: "failed".to_string(),
                                execution_path: chain_state.execution_path.clone(),
                            },
                            namespace: namespace.to_string(),
                            tenant: tenant.to_string(),
                            action_type: Some(chain_state.chain_name.clone()),
                            action_id: Some(chain_state.origin_action.id.to_string()),
                        });
                        warn!(
                            chain_id = %chain_id,
                            step = %step_config.name,
                            "chain step failed, aborting"
                        );
                    }
                    acteon_core::chain::StepFailurePolicy::Skip => {
                        // For skip, also evaluate branch conditions (a failed
                        // step may branch to a recovery step).
                        let skip_result = chain_state.step_results[step_idx]
                            .as_ref()
                            .expect("step result was just set")
                            .clone();
                        let next_step_idx = Self::resolve_next_step(
                            &chain_config,
                            step_idx,
                            &skip_result,
                            &step_index_map,
                        );

                        if let Some(next_idx) = next_step_idx {
                            chain_state.current_step = next_idx;
                            chain_state.updated_at = now;
                            chain_state
                                .execution_path
                                .push(chain_config.steps[next_idx].name.clone());
                            self.persist_chain_state(&chain_key, &mut chain_state, None)
                                .await?;
                            let ready_at = chain_config.steps[next_idx]
                                .delay_seconds
                                .map_or(0, |d| now.timestamp_millis() + (d.cast_signed() * 1000));
                            self.state.index_chain_ready(&pending_key, ready_at).await?;
                            // step failed, Skip, more steps
                            self.emit_chain_step_audit(
                                &chain_state,
                                step_config,
                                step_idx,
                                "chain_step_skipped",
                                &skip_result,
                                step_duration,
                                Some(&step_payload),
                            )
                            .await;
                            self.emit_stream_event(StreamEvent {
                                id: uuid::Uuid::now_v7().to_string(),
                                timestamp: self.clock.now(),
                                event_type: StreamEventType::ChainStepCompleted {
                                    chain_id: chain_id.to_string(),
                                    step_name: step_config.name.clone(),
                                    step_index: step_idx,
                                    success: false,
                                    next_step: Some(chain_config.steps[next_idx].name.clone()),
                                },
                                namespace: namespace.to_string(),
                                tenant: tenant.to_string(),
                                action_type: Some(chain_step_action_type(step_config)),
                                action_id: Some(chain_state.origin_action.id.to_string()),
                            });
                        } else {
                            chain_state.status = ChainStatus::Completed;
                            chain_state.updated_at = now;
                            self.persist_chain_state(
                                &chain_key,
                                &mut chain_state,
                                self.completed_chain_ttl,
                            )
                            .await?;
                            self.cleanup_pending_chain(namespace, tenant, chain_id)
                                .await?;
                            self.metrics.increment_chains_completed();
                            // step failed, Skip, chain completed
                            self.emit_chain_step_audit(
                                &chain_state,
                                step_config,
                                step_idx,
                                "chain_step_skipped",
                                &skip_result,
                                step_duration,
                                Some(&step_payload),
                            )
                            .await;
                            self.emit_chain_terminal_audit(&chain_state, "chain_completed")
                                .await;
                            self.emit_stream_event(StreamEvent {
                                id: uuid::Uuid::now_v7().to_string(),
                                timestamp: self.clock.now(),
                                event_type: StreamEventType::ChainStepCompleted {
                                    chain_id: chain_id.to_string(),
                                    step_name: step_config.name.clone(),
                                    step_index: step_idx,
                                    success: false,
                                    next_step: None,
                                },
                                namespace: namespace.to_string(),
                                tenant: tenant.to_string(),
                                action_type: Some(chain_step_action_type(step_config)),
                                action_id: Some(chain_state.origin_action.id.to_string()),
                            });
                            self.emit_stream_event(StreamEvent {
                                id: uuid::Uuid::now_v7().to_string(),
                                timestamp: self.clock.now(),
                                event_type: StreamEventType::ChainCompleted {
                                    chain_id: chain_id.to_string(),
                                    status: "completed".to_string(),
                                    execution_path: chain_state.execution_path.clone(),
                                },
                                namespace: namespace.to_string(),
                                tenant: tenant.to_string(),
                                action_type: Some(chain_state.chain_name.clone()),
                                action_id: Some(chain_state.origin_action.id.to_string()),
                            });
                        }
                    }
                    acteon_core::chain::StepFailurePolicy::Dlq => {
                        if let Some(ref dlq) = self.dlq
                            && dlq
                                .push(step_action, err.message.clone(), err.attempts)
                                .await
                                .is_err()
                        {
                            tracing::error!(
                                "failed action was not retained in dead-letter storage"
                            );
                        }
                        chain_state.status = ChainStatus::Failed;
                        chain_state.updated_at = now;
                        self.persist_chain_state(
                            &chain_key,
                            &mut chain_state,
                            self.completed_chain_ttl,
                        )
                        .await?;
                        self.cleanup_pending_chain(namespace, tenant, chain_id)
                            .await?;
                        self.metrics.increment_chains_failed();
                        // #8: step failed, Dlq
                        if let Some(ref sr) = chain_state.step_results[step_idx] {
                            self.emit_chain_step_audit(
                                &chain_state,
                                step_config,
                                step_idx,
                                "chain_step_failed",
                                sr,
                                step_duration,
                                Some(&step_payload),
                            )
                            .await;
                        }
                        self.emit_chain_terminal_audit(&chain_state, "chain_failed")
                            .await;
                        if let Some(ref sr) = chain_state.step_results[step_idx] {
                            self.emit_stream_event(StreamEvent {
                                id: uuid::Uuid::now_v7().to_string(),
                                timestamp: self.clock.now(),
                                event_type: StreamEventType::ChainStepCompleted {
                                    chain_id: chain_id.to_string(),
                                    step_name: sr.step_name.clone(),
                                    step_index: step_idx,
                                    success: false,
                                    next_step: None,
                                },
                                namespace: namespace.to_string(),
                                tenant: tenant.to_string(),
                                action_type: Some(chain_step_action_type(step_config)),
                                action_id: Some(chain_state.origin_action.id.to_string()),
                            });
                        }
                        self.emit_stream_event(StreamEvent {
                            id: uuid::Uuid::now_v7().to_string(),
                            timestamp: self.clock.now(),
                            event_type: StreamEventType::ChainCompleted {
                                chain_id: chain_id.to_string(),
                                status: "failed".to_string(),
                                execution_path: chain_state.execution_path.clone(),
                            },
                            namespace: namespace.to_string(),
                            tenant: tenant.to_string(),
                            action_type: Some(chain_state.chain_name.clone()),
                            action_id: Some(chain_state.origin_action.id.to_string()),
                        });
                    }
                }
            }
            _ => {
                // Unexpected outcome — treat as failure.
                chain_state.step_results[step_idx] = Some(StepResult {
                    step_name: step_config.name.clone(),
                    success: false,
                    response_body: None,
                    error: Some(format!("unexpected outcome: {outcome:?}")),
                    completed_at: now,
                    attempt: None,
                    started_at: None,
                });
                chain_state.status = ChainStatus::Failed;
                chain_state.updated_at = now;
                self.persist_chain_state(&chain_key, &mut chain_state, self.completed_chain_ttl)
                    .await?;
                self.cleanup_pending_chain(namespace, tenant, chain_id)
                    .await?;
                self.metrics.increment_chains_failed();
                // #9: unexpected outcome
                if let Some(ref sr) = chain_state.step_results[step_idx] {
                    self.emit_chain_step_audit(
                        &chain_state,
                        step_config,
                        step_idx,
                        "chain_step_failed",
                        sr,
                        step_duration,
                        Some(&step_payload),
                    )
                    .await;
                }
                self.emit_chain_terminal_audit(&chain_state, "chain_failed")
                    .await;
                self.emit_stream_event(StreamEvent {
                    id: uuid::Uuid::now_v7().to_string(),
                    timestamp: self.clock.now(),
                    event_type: StreamEventType::ChainStepCompleted {
                        chain_id: chain_id.to_string(),
                        step_name: step_config.name.clone(),
                        step_index: step_idx,
                        success: false,
                        next_step: None,
                    },
                    namespace: namespace.to_string(),
                    tenant: tenant.to_string(),
                    action_type: Some(chain_step_action_type(step_config)),
                    action_id: Some(chain_state.origin_action.id.to_string()),
                });
                self.emit_stream_event(StreamEvent {
                    id: uuid::Uuid::now_v7().to_string(),
                    timestamp: self.clock.now(),
                    event_type: StreamEventType::ChainCompleted {
                        chain_id: chain_id.to_string(),
                        status: "failed".to_string(),
                        execution_path: chain_state.execution_path.clone(),
                    },
                    namespace: namespace.to_string(),
                    tenant: tenant.to_string(),
                    action_type: Some(chain_state.chain_name.clone()),
                    action_id: Some(chain_state.origin_action.id.to_string()),
                });
            }
        }

        // Clean up the dedup key after the step result has been persisted.
        let _ = self.state.delete(&step_dedup_key).await;

        guard
            .release()
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;

        // A2A bridge: if this chain backs an A2A Task, project the
        // chain's current status onto the task. The chain row is
        // authoritative — load the final state and project best-
        // effort (a projection hiccup must not unwind the chain
        // mutation that just succeeded).
        if let Ok(Some(chain)) = self.get_chain_status(namespace, tenant, chain_id).await {
            self.project_chain_to_task(&chain).await;
        }

        Ok(())
    }

    /// Earliest wake deadline for a parked chain: the step's own deadline
    /// (timer fire, signal/worker timeout) or the chain-level `expires_at`,
    /// whichever comes first. Chains parked on an untimed wait still wake
    /// at `expires_at` so the chain-level timeout is enforced.
    pub(crate) fn park_wake_at_ms(
        step_deadline: Option<chrono::DateTime<Utc>>,
        expires_at: Option<chrono::DateTime<Utc>>,
    ) -> Option<i64> {
        match (step_deadline, expires_at) {
            (Some(a), Some(b)) => Some(a.min(b).timestamp_millis()),
            (Some(a), None) => Some(a.timestamp_millis()),
            (None, Some(b)) => Some(b.timestamp_millis()),
            (None, None) => None,
        }
    }

    /// Determine the next step index after a step completes, considering branch
    /// conditions on the completed step.
    ///
    /// Returns `Some(index)` for the next step to execute, or `None` if the
    /// chain should complete (no more steps).
    fn resolve_next_step(
        chain_config: &ChainConfig,
        step_idx: usize,
        step_result: &StepResult,
        step_index_map: &HashMap<String, usize>,
    ) -> Option<usize> {
        // Defensive: `step_idx` comes from persisted chain state and the
        // definition may have shrunk under it (see `advance_chain`). Treat an
        // out-of-bounds index as "no next step" rather than panicking.
        let step_config = chain_config.steps.get(step_idx)?;

        // If the step has branches, evaluate them.
        if step_config.has_branches() {
            // Evaluate branch conditions in order; first match wins.
            for branch in &step_config.branches {
                if branch.evaluate(step_result) {
                    return step_index_map.get(&branch.target).copied();
                }
            }

            // No branch matched — use default_next if set.
            if let Some(ref default_next) = step_config.default_next {
                return step_index_map.get(default_next).copied();
            }

            // Branches were defined but none matched and no default_next —
            // fall through to sequential advancement.
            debug!(
                step = step_config.name,
                "branch conditions defined but none matched and no default_next; \
                 falling through to sequential advancement"
            );
        }

        // Fall through to sequential advancement.
        let next = step_idx + 1;
        if next < chain_config.steps.len() {
            Some(next)
        } else {
            None
        }
    }

    /// Record a resolved wait step (timer fired, signal received, worker
    /// task completed) and advance the chain to the next step or complete
    /// it. Mirrors the provider-step success path. Caller holds the chain
    /// lock and releases it afterwards.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn complete_wait_step(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        chain_key: &StateKey,
        pending_key: &StateKey,
        chain_config: &ChainConfig,
        chain_state: &mut ChainState,
        step_idx: usize,
        step_config: &ChainStepConfig,
        step_result: StepResult,
        step_index_map: &HashMap<String, usize>,
        audit_outcome: &str,
    ) -> Result<(), GatewayError> {
        let now = self.clock.now();
        chain_state.step_results[step_idx] = Some(step_result.clone());

        let next_step_idx =
            Self::resolve_next_step(chain_config, step_idx, &step_result, step_index_map);

        if let Some(next_idx) = next_step_idx {
            chain_state.current_step = next_idx;
            chain_state.updated_at = now;
            chain_state
                .execution_path
                .push(chain_config.steps[next_idx].name.clone());
            self.persist_chain_state(chain_key, chain_state, None)
                .await?;
            let ready_at = chain_config.steps[next_idx]
                .delay_seconds
                .map_or(0, |d| now.timestamp_millis() + (d.cast_signed() * 1000));
            self.state.index_chain_ready(pending_key, ready_at).await?;
            self.emit_chain_step_audit(
                chain_state,
                step_config,
                step_idx,
                audit_outcome,
                &step_result,
                Duration::ZERO,
                None,
            )
            .await;
            self.emit_stream_event(StreamEvent {
                id: uuid::Uuid::now_v7().to_string(),
                timestamp: self.clock.now(),
                event_type: StreamEventType::ChainStepCompleted {
                    chain_id: chain_id.to_string(),
                    step_name: step_config.name.clone(),
                    step_index: step_idx,
                    success: step_result.success,
                    next_step: Some(chain_config.steps[next_idx].name.clone()),
                },
                namespace: namespace.to_string(),
                tenant: tenant.to_string(),
                action_type: Some(chain_step_action_type(step_config)),
                action_id: Some(chain_state.origin_action.id.to_string()),
            });
        } else {
            chain_state.status = ChainStatus::Completed;
            chain_state.updated_at = now;
            self.persist_chain_state(chain_key, chain_state, self.completed_chain_ttl)
                .await?;
            self.cleanup_pending_chain(namespace, tenant, chain_id)
                .await?;
            self.metrics.increment_chains_completed();
            self.emit_chain_step_audit(
                chain_state,
                step_config,
                step_idx,
                audit_outcome,
                &step_result,
                Duration::ZERO,
                None,
            )
            .await;
            self.emit_chain_terminal_audit(chain_state, "chain_completed")
                .await;
            self.emit_stream_event(StreamEvent {
                id: uuid::Uuid::now_v7().to_string(),
                timestamp: self.clock.now(),
                event_type: StreamEventType::ChainStepCompleted {
                    chain_id: chain_id.to_string(),
                    step_name: step_config.name.clone(),
                    step_index: step_idx,
                    success: step_result.success,
                    next_step: None,
                },
                namespace: namespace.to_string(),
                tenant: tenant.to_string(),
                action_type: Some(chain_step_action_type(step_config)),
                action_id: Some(chain_state.origin_action.id.to_string()),
            });
            self.emit_stream_event(StreamEvent {
                id: uuid::Uuid::now_v7().to_string(),
                timestamp: self.clock.now(),
                event_type: StreamEventType::ChainCompleted {
                    chain_id: chain_id.to_string(),
                    status: "completed".to_string(),
                    execution_path: chain_state.execution_path.clone(),
                },
                namespace: namespace.to_string(),
                tenant: tenant.to_string(),
                action_type: Some(chain_state.chain_name.clone()),
                action_id: Some(chain_state.origin_action.id.to_string()),
            });
            info!(chain_id = %chain_id, "chain completed successfully");
        }
        Ok(())
    }

    /// Record a failed wait/worker step and apply the step's failure policy
    /// (`skip` advances; `abort` / `dlq` fail the chain). Caller holds the
    /// chain lock and releases it afterwards.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn fail_wait_step(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        chain_key: &StateKey,
        pending_key: &StateKey,
        chain_config: &ChainConfig,
        chain_state: &mut ChainState,
        step_idx: usize,
        step_config: &ChainStepConfig,
        step_result: StepResult,
        step_index_map: &HashMap<String, usize>,
    ) -> Result<(), GatewayError> {
        let now = self.clock.now();
        let step_policy = step_config
            .on_failure
            .as_ref()
            .unwrap_or(&acteon_core::chain::StepFailurePolicy::Abort);

        if *step_policy == acteon_core::chain::StepFailurePolicy::Skip {
            return self
                .complete_wait_step(
                    namespace,
                    tenant,
                    chain_id,
                    chain_key,
                    pending_key,
                    chain_config,
                    chain_state,
                    step_idx,
                    step_config,
                    step_result,
                    step_index_map,
                    "chain_step_skipped",
                )
                .await;
        }

        // Abort / Dlq: fail the chain. (Wait steps have no dispatchable
        // action to push to the DLQ, so Dlq degrades to Abort here.)
        chain_state.step_results[step_idx] = Some(step_result.clone());
        chain_state.status = ChainStatus::Failed;
        chain_state.updated_at = now;
        self.persist_chain_state(chain_key, chain_state, self.completed_chain_ttl)
            .await?;
        self.cleanup_pending_chain(namespace, tenant, chain_id)
            .await?;
        self.metrics.increment_chains_failed();
        self.emit_chain_step_audit(
            chain_state,
            step_config,
            step_idx,
            "chain_step_failed",
            &step_result,
            Duration::ZERO,
            None,
        )
        .await;
        self.emit_chain_terminal_audit(chain_state, "chain_failed")
            .await;
        self.emit_stream_event(StreamEvent {
            id: uuid::Uuid::now_v7().to_string(),
            timestamp: self.clock.now(),
            event_type: StreamEventType::ChainStepCompleted {
                chain_id: chain_id.to_string(),
                step_name: step_config.name.clone(),
                step_index: step_idx,
                success: false,
                next_step: None,
            },
            namespace: namespace.to_string(),
            tenant: tenant.to_string(),
            action_type: Some(chain_step_action_type(step_config)),
            action_id: Some(chain_state.origin_action.id.to_string()),
        });
        self.emit_stream_event(StreamEvent {
            id: uuid::Uuid::now_v7().to_string(),
            timestamp: self.clock.now(),
            event_type: StreamEventType::ChainCompleted {
                chain_id: chain_id.to_string(),
                status: "failed".to_string(),
                execution_path: chain_state.execution_path.clone(),
            },
            namespace: namespace.to_string(),
            tenant: tenant.to_string(),
            action_type: Some(chain_state.chain_name.clone()),
            action_id: Some(chain_state.origin_action.id.to_string()),
        });
        warn!(
            chain_id = %chain_id,
            step = %step_config.name,
            "wait step failed, aborting chain"
        );
        Ok(())
    }

    /// Find an existing child chain for a sub-chain step.
    ///
    /// Consults the parent's cached child IDs, then the authoritative child
    /// rows. A child row is written before its parent can persist the reverse
    /// link, so the fallback prevents an interrupted admission from starting a
    /// second child on retry.
    async fn find_child_chain_for_step(
        &self,
        parent: &ChainState,
        sub_chain_name: &str,
        step_idx: usize,
    ) -> Result<Option<ChainState>, GatewayError> {
        let admission = StateKey::new(
            parent.namespace.as_str(),
            parent.tenant.as_str(),
            KeyKind::Custom(crate::execution::CHAIN_CHILD_ADMISSION_KIND.into()),
            format!("{}:{step_idx}", parent.chain_id),
        );
        if let Some(child_id) = self.state.get(&admission).await?
            && let Some(child) = self
                .get_chain_status(&parent.namespace, &parent.tenant, &child_id)
                .await?
            && child.parent_chain_id.as_deref() == Some(parent.chain_id.as_str())
            && child.parent_step_index == Some(step_idx)
            && child.chain_name == sub_chain_name
        {
            return Ok(Some(child));
        }
        for child_id in &parent.child_chain_ids {
            let child_key = StateKey::new(
                parent.namespace.as_str(),
                parent.tenant.as_str(),
                KeyKind::Chain,
                child_id,
            );
            if let Some(raw) = self.state.get(&child_key).await? {
                let json = self.decrypt_state_value(&raw)?;
                if let Ok(child_state) = serde_json::from_str::<ChainState>(&json)
                    && child_state.chain_name == sub_chain_name
                    && child_state.parent_step_index == Some(step_idx)
                {
                    return Ok(Some(child_state));
                }
            }
        }

        // A recoverable reverse projection avoids scanning the tenant's entire
        // execution population after an interrupted parent-link write.
        for child_id in self
            .indexed_child_chain_ids(
                parent.namespace.as_str(),
                parent.tenant.as_str(),
                parent.chain_id.as_str(),
            )
            .await?
        {
            let Some(child_state) = self
                .get_chain_status(&parent.namespace, &parent.tenant, &child_id)
                .await?
            else {
                continue;
            };
            if child_state.parent_chain_id.as_deref() == Some(parent.chain_id.as_str())
                && child_state.parent_step_index == Some(step_idx)
                && child_state.chain_name == sub_chain_name
            {
                return Ok(Some(child_state));
            }
        }
        Ok(None)
    }

    /// Return child execution IDs from the recoverable reverse projection.
    /// Every result is revalidated from canonical state by cancellation.
    async fn find_child_chain_ids(&self, parent: &ChainState) -> Result<Vec<String>, GatewayError> {
        let mut child_ids = Vec::new();
        for child_id in self
            .indexed_child_chain_ids(
                parent.namespace.as_str(),
                parent.tenant.as_str(),
                parent.chain_id.as_str(),
            )
            .await?
        {
            let Some(child_state) = self
                .get_chain_status(&parent.namespace, &parent.tenant, &child_id)
                .await?
            else {
                continue;
            };
            if child_state.namespace == parent.namespace
                && child_state.tenant == parent.tenant
                && child_state.chain_id == child_id
                && child_state.parent_chain_id.as_deref() == Some(parent.chain_id.as_str())
            {
                child_ids.push(child_state.chain_id);
            }
        }
        Ok(child_ids)
    }

    /// Handle a parallel step: resolve sub-step payloads, dispatch concurrently,
    /// aggregate results, and advance the chain.
    ///
    /// Extracted from `advance_chain()` to keep the async state machine smaller
    /// (avoids stack overflows in debug builds).
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    async fn advance_chain_parallel(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        chain_key: &StateKey,
        pending_key: &StateKey,
        step_idx: usize,
        step_config: &ChainStepConfig,
        chain_config: &ChainConfig,
        chain_state: &mut ChainState,
        step_index_map: &HashMap<String, usize>,
        guard: Box<dyn acteon_state::LockGuard>,
    ) -> Result<(), GatewayError> {
        let StepKind::Parallel(group) = step_config.kind() else {
            unreachable!("advance_chain_parallel called on a non-parallel step")
        };

        // Detect whether we are resuming after a crash. If `parallel_state` is
        // already set for this step, sub-steps that already have results in
        // `parallel_sub_results` can be skipped.
        let is_resuming = chain_state
            .parallel_state
            .as_ref()
            .is_some_and(|ps| ps.step_index == step_idx);

        if is_resuming {
            let completed = chain_state.parallel_sub_results.len();
            let total = group.steps.len();
            info!(
                chain_id = %chain_id,
                step = %step_config.name,
                completed,
                total,
                "resuming parallel group — dispatching {remaining} pending sub-steps",
                remaining = total - completed,
            );
        }

        // Determine which sub-steps need dispatching (all on first entry,
        // only missing on resumption).
        let decided = self.provider_execution.requires_authority()
            && ((matches!(group.join, acteon_core::chain::ParallelJoinPolicy::Any)
                && chain_state
                    .parallel_sub_results
                    .values()
                    .any(|result| result.success))
                || (matches!(
                    group.on_failure,
                    acteon_core::chain::ParallelFailurePolicy::FailFast
                ) && chain_state
                    .parallel_sub_results
                    .values()
                    .any(|result| !result.success)));
        let retained_pending = match &chain_state.wait_state {
            Some(WaitState::Provider { pending, .. }) => Some(pending),
            _ => None,
        };
        let pending_sub_steps: Vec<&ChainStepConfig> = group
            .steps
            .iter()
            .filter(|s| {
                !chain_state.parallel_sub_results.contains_key(&s.name)
                    && (!decided
                        || retained_pending.is_some_and(|pending| {
                            pending
                                .iter()
                                .any(|call| call.step_path.last() == Some(&s.name))
                        }))
            })
            .collect();

        // --- Per-sub-step dedup keys (only for pending sub-steps) ---
        let dedup_ttl = chain_state.expires_at.map_or(
            Duration::from_secs(86400), // 24h default
            |ea| {
                let remaining = ea - self.clock.now();
                Duration::from_secs(remaining.num_seconds().max(1).cast_unsigned())
            },
        );
        let mut sub_dedup_keys = Vec::with_capacity(pending_sub_steps.len());
        for sub_step in &pending_sub_steps {
            let key = StateKey::new(
                namespace,
                tenant,
                KeyKind::Dedup,
                format!(
                    "chain-step:{chain_id}:{}:{}",
                    step_config.name, sub_step.name
                ),
            );
            self.state
                .check_and_set(&key, "dispatched", Some(dedup_ttl))
                .await?;
            sub_dedup_keys.push(key);
        }

        // --- Persist ParallelExecutionState (only on first entry) ---
        if !is_resuming {
            let parallel_state = acteon_core::chain::ParallelExecutionState {
                step_name: step_config.name.clone(),
                step_index: step_idx,
                sub_steps: group
                    .steps
                    .iter()
                    .map(|s| {
                        (
                            s.name.clone(),
                            acteon_core::chain::ParallelSubStepStatus::Pending,
                        )
                    })
                    .collect(),
                started_at: self.clock.now(),
                expires_at: group.timeout_seconds.map(|secs| {
                    self.clock.now()
                        + chrono::Duration::seconds(i64::try_from(secs).unwrap_or(i64::MAX))
                }),
            };
            chain_state.status = ChainStatus::WaitingParallel;
            chain_state.parallel_state = Some(parallel_state);
            chain_state.updated_at = self.clock.now();
            self.persist_chain_state(chain_key, chain_state, None)
                .await?;
        }

        // Resolve payloads and build futures only for pending sub-steps.
        // `sub_payloads` is indexed in parallel with `pending_sub_steps`.
        let mut sub_payloads: Vec<serde_json::Value> = Vec::with_capacity(pending_sub_steps.len());
        let planned_state = &*chain_state;
        let sub_step_futures: Vec<_> = pending_sub_steps
            .iter()
            .map(|sub_step| {
                let sub_payload = crate::chain::resolve_template(
                    &sub_step.payload_template,
                    &chain_state.origin_action,
                    &chain_state.step_results,
                    &chain_config.steps,
                    chain_id,
                    step_idx,
                    &chain_state.execution_path,
                    &chain_state.parallel_sub_results,
                );
                sub_payloads.push(sub_payload.clone());
                let sub_action = Action::new(
                    namespace,
                    tenant,
                    sub_step.provider.as_str(),
                    &sub_step.action_type,
                    sub_payload,
                );
                let sub_name = sub_step.name.clone();
                async move {
                    let start = self.clock.monotonic();
                    let outcome = self
                        .execute_planned_chain_action(
                            planned_state,
                            &[step_config.name.clone(), sub_name.clone()],
                            1,
                            &sub_action,
                        )
                        .await;
                    (
                        sub_name,
                        outcome,
                        self.clock.monotonic().saturating_sub(start),
                    )
                }
            })
            .collect();

        // Compliance fail-closed (pre-pass): durably record intent for EVERY
        // pending sub-step BEFORE any provider runs. The futures above are lazy
        // (not yet awaited), so a single intent-write failure here aborts the
        // whole group with nothing executed and nothing recorded into
        // `parallel_sub_results`. We drop the per-sub-step dedup claims and
        // re-arm the chain in the ready index so the entire group re-runs on a
        // later tick — giving the parallel path the same all-or-nothing,
        // transient-retry semantics as the sequential step path (rather than
        // recording a sub-step as failed, which is permanent and asymmetric).
        if self.sync_audit_writes() && self.audit.is_some() {
            for (sub_step, sub_payload) in pending_sub_steps.iter().zip(sub_payloads.iter()) {
                let sub_action = Action::new(
                    namespace,
                    tenant,
                    sub_step.provider.as_str(),
                    &sub_step.action_type,
                    sub_payload.clone(),
                );
                if let Err(e) = self
                    .write_step_intent(&sub_action, chain_id, chain_state.caller.as_ref())
                    .await
                {
                    warn!(
                        error = %e,
                        sub_step = %sub_step.name,
                        chain_id = %chain_id,
                        "parallel sub-step intent audit write failed — failing the group closed for retry"
                    );
                    for k in &sub_dedup_keys {
                        let _ = self.state.delete(k).await;
                    }
                    let retry_at =
                        (self.clock.now() + chrono::Duration::seconds(5)).timestamp_millis();
                    let _ = self.state.index_chain_ready(pending_key, retry_at).await;
                    guard
                        .release()
                        .await
                        .map_err(|le| GatewayError::LockFailed(le.to_string()))?;
                    return Err(e);
                }
            }
        }

        // On resumption, honour the original deadline rather than starting a
        // fresh full timeout. Falls back to the configured (or default) value
        // when there is no persisted expiry.
        let group_timeout = if is_resuming {
            chain_state
                .parallel_state
                .as_ref()
                .and_then(|ps| ps.expires_at)
                .map(|ea| {
                    let remaining = ea - self.clock.now();
                    Duration::from_secs(remaining.num_seconds().max(1).cast_unsigned())
                })
        } else {
            None
        }
        .unwrap_or_else(|| {
            group
                .timeout_seconds
                .map_or(Duration::from_secs(300), Duration::from_secs)
        });

        let group_result = acteon_time::timeout(
            self.clock.as_ref(),
            group_timeout,
            self.execute_parallel_group(
                sub_step_futures,
                &group.join,
                &group.on_failure,
                group.max_concurrency,
            ),
        )
        .await;
        let group_result = if group_result.is_err() && self.provider_execution.requires_authority()
        {
            let mut observed = Vec::new();
            for (sub_step, payload) in pending_sub_steps.iter().zip(&sub_payloads) {
                let action = Action::new(
                    namespace,
                    tenant,
                    sub_step.provider.as_str(),
                    &sub_step.action_type,
                    payload.clone(),
                );
                let path = vec![step_config.name.clone(), sub_step.name.clone()];
                let outcome = match self
                    .observe_planned_chain_action(chain_state, &path, 1, &action)
                    .await
                {
                    Ok(Some(outcome)) => outcome,
                    Ok(None) => ActionOutcome::Failed(acteon_core::ActionError {
                        code: "PARALLEL_TIMEOUT_BEFORE_START".into(),
                        message: "Parallel deadline passed without a registered provider attempt"
                            .into(),
                        retryable: false,
                        attempts: 0,
                    }),
                    Err(error) => return Err(GatewayError::ChainError(error.message)),
                };
                observed.push((sub_step.name.clone(), outcome, group_timeout));
            }
            Ok(observed)
        } else {
            group_result
        };
        let Ok(results) = group_result else {
            // Timeout — mark the parent step as failed.
            let now = self.clock.now();
            let parent_result = StepResult {
                step_name: step_config.name.clone(),
                success: false,
                response_body: None,
                error: Some(format!("parallel group timed out after {group_timeout:?}")),
                completed_at: now,
                attempt: None,
                started_at: None,
            };
            chain_state.step_results[step_idx] = Some(parent_result.clone());
            chain_state.status = ChainStatus::Failed;
            chain_state.parallel_state = None;
            chain_state.updated_at = now;
            self.persist_chain_state(chain_key, chain_state, self.completed_chain_ttl)
                .await?;
            self.cleanup_pending_chain(namespace, tenant, chain_id)
                .await?;
            self.metrics.increment_chains_failed();
            // Emit parent step audit + stream events for timeout.
            self.emit_parallel_step_audit(
                chain_state,
                step_config,
                step_idx,
                "chain_step_failed",
                &parent_result,
                group_timeout,
                None,
                None,
            )
            .await;
            self.emit_chain_terminal_audit(chain_state, "chain_failed")
                .await;
            self.emit_stream_event(StreamEvent {
                id: uuid::Uuid::now_v7().to_string(),
                timestamp: now,
                event_type: StreamEventType::ChainStepCompleted {
                    chain_id: chain_id.to_string(),
                    step_name: step_config.name.clone(),
                    step_index: step_idx,
                    success: false,
                    next_step: None,
                },
                namespace: namespace.to_string(),
                tenant: tenant.to_string(),
                action_type: Some(chain_step_action_type(step_config)),
                action_id: Some(chain_state.origin_action.id.to_string()),
            });
            self.emit_stream_event(StreamEvent {
                id: uuid::Uuid::now_v7().to_string(),
                timestamp: now,
                event_type: StreamEventType::ChainCompleted {
                    chain_id: chain_id.to_string(),
                    status: "failed".to_string(),
                    execution_path: chain_state.execution_path.clone(),
                },
                namespace: namespace.to_string(),
                tenant: tenant.to_string(),
                action_type: Some(chain_state.chain_name.clone()),
                action_id: Some(chain_state.origin_action.id.to_string()),
            });
            // Clean up dedup keys.
            for key in &sub_dedup_keys {
                let _ = self.state.delete(key).await;
            }
            guard
                .release()
                .await
                .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
            return Ok(());
        };

        // --- Aggregate results and emit sub-step audit records ---
        let mut merged_body = serde_json::Map::new();
        let mut all_success = true;
        let mut any_success = false;
        let now = self.clock.now();

        // Lookup from sub-step name → index into `pending_sub_steps` / `sub_payloads`
        // (only the freshly-dispatched ones). Used to find the audit payload.
        let pending_index: HashMap<&str, usize> = pending_sub_steps
            .iter()
            .enumerate()
            .map(|(i, s)| (s.name.as_str(), i))
            .collect();

        // Full config lookup for provider info on any sub-step.
        let full_config_index: HashMap<&str, &ChainStepConfig> =
            group.steps.iter().map(|s| (s.name.as_str(), s)).collect();

        // Process freshly-dispatched results.
        let mut pending_provider = Vec::new();
        for (sub_name, outcome, elapsed) in &results {
            if let ActionOutcome::ProviderPending(work) = outcome {
                pending_provider.push(acteon_core::chain::PendingProviderStep {
                    step_path: vec![step_config.name.clone(), sub_name.clone()],
                    provider: full_config_index[sub_name.as_str()].provider.clone(),
                    work: work.clone(),
                });
                continue;
            }
            let (success, body, error) = match outcome {
                ActionOutcome::Executed(resp) => (true, Some(resp.body.clone()), None),
                ActionOutcome::Failed(err) => (false, None, Some(err.message.clone())),
                other => (false, None, Some(format!("{other:?}"))),
            };

            let sub_result = StepResult {
                step_name: sub_name.clone(),
                success,
                response_body: body.clone(),
                error,
                completed_at: now,
                attempt: None,
                started_at: None,
            };
            chain_state
                .parallel_sub_results
                .insert(sub_name.clone(), sub_result.clone());

            // Emit sub-step audit record (only for freshly dispatched steps).
            if let Some(sub_config) = full_config_index.get(sub_name.as_str()) {
                let audit_outcome = if success {
                    "chain_step_completed"
                } else {
                    "chain_step_failed"
                };
                let audit_payload = pending_index
                    .get(sub_name.as_str())
                    .and_then(|&i| sub_payloads.get(i));
                self.emit_parallel_step_audit(
                    chain_state,
                    sub_config,
                    step_idx,
                    audit_outcome,
                    &sub_result,
                    *elapsed,
                    audit_payload,
                    Some(&step_config.name),
                )
                .await;
            }

            if success {
                any_success = true;
                if let Some(b) = body {
                    merged_body.insert(sub_name.clone(), b);
                }
            } else {
                all_success = false;
            }
        }

        // Fold in pre-existing results from a prior run (resumption case).
        // These were already audited in the previous invocation — no new audit
        // records are emitted for them.
        for (sub_name, sr) in &chain_state.parallel_sub_results {
            // Skip results we just processed above (already in merged_body /
            // already counted towards all_success / any_success).
            if results.iter().any(|(name, _, _)| name == sub_name) {
                continue;
            }
            if sr.success {
                any_success = true;
                if let Some(ref b) = sr.response_body {
                    merged_body.insert(sub_name.clone(), b.clone());
                }
            } else {
                all_success = false;
            }
        }

        if !pending_provider.is_empty() {
            let next_poll_at = now + chrono::Duration::seconds(5);
            chain_state.status = ChainStatus::WaitingProvider;
            chain_state.wait_state = Some(WaitState::Provider {
                step_index: step_idx,
                attempt: 1,
                pending: pending_provider,
                next_poll_at,
            });
            chain_state.updated_at = now;
            self.persist_chain_state(chain_key, chain_state, None)
                .await?;
            self.state
                .index_chain_ready(pending_key, next_poll_at.timestamp_millis())
                .await?;
            guard
                .release()
                .await
                .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
            return Ok(());
        }
        chain_state.wait_state = None;

        let parent_success = match group.join {
            acteon_core::chain::ParallelJoinPolicy::All => all_success,
            acteon_core::chain::ParallelJoinPolicy::Any => any_success,
        };

        let parent_result = StepResult {
            step_name: step_config.name.clone(),
            success: parent_success,
            response_body: Some(serde_json::Value::Object(merged_body)),
            error: if parent_success {
                None
            } else {
                Some("one or more parallel sub-steps failed".to_string())
            },
            completed_at: now,
            attempt: None,
            started_at: None,
        };
        chain_state.step_results[step_idx] = Some(parent_result.clone());
        // Clear parallel execution state now that results are collected.
        chain_state.parallel_state = None;
        // Keep a reference to the merged body for the parent audit record so
        // that downstream branching logic can be debugged from the audit trail.
        let parent_audit_payload = parent_result.response_body.clone();

        // Compute an approximate parent-step duration from the max sub-step elapsed.
        let parent_duration = results
            .iter()
            .map(|(_, _, d)| *d)
            .max()
            .unwrap_or(Duration::ZERO);

        if parent_success {
            // Evaluate branches on the parent parallel step.
            let next_step_idx =
                Self::resolve_next_step(chain_config, step_idx, &parent_result, step_index_map);

            if let Some(next_idx) = next_step_idx {
                chain_state.current_step = next_idx;
                chain_state.updated_at = now;
                chain_state
                    .execution_path
                    .push(chain_config.steps[next_idx].name.clone());
                self.persist_chain_state(chain_key, chain_state, None)
                    .await?;
                let ready_at = chain_config.steps[next_idx]
                    .delay_seconds
                    .map_or(0, |d| now.timestamp_millis() + (d.cast_signed() * 1000));
                self.state.index_chain_ready(pending_key, ready_at).await?;
                // Parent step audit + stream events: success, more steps.
                self.emit_parallel_step_audit(
                    chain_state,
                    step_config,
                    step_idx,
                    "chain_step_completed",
                    &parent_result,
                    parent_duration,
                    parent_audit_payload.as_ref(),
                    None,
                )
                .await;
                self.emit_stream_event(StreamEvent {
                    id: uuid::Uuid::now_v7().to_string(),
                    timestamp: now,
                    event_type: StreamEventType::ChainStepCompleted {
                        chain_id: chain_id.to_string(),
                        step_name: step_config.name.clone(),
                        step_index: step_idx,
                        success: true,
                        next_step: Some(chain_config.steps[next_idx].name.clone()),
                    },
                    namespace: namespace.to_string(),
                    tenant: tenant.to_string(),
                    action_type: Some(chain_step_action_type(step_config)),
                    action_id: Some(chain_state.origin_action.id.to_string()),
                });
            } else {
                chain_state.status = ChainStatus::Completed;
                chain_state.updated_at = now;
                self.persist_chain_state(chain_key, chain_state, self.completed_chain_ttl)
                    .await?;
                self.cleanup_pending_chain(namespace, tenant, chain_id)
                    .await?;
                self.metrics.increment_chains_completed();
                // Parent step audit + stream events: success, chain completed.
                self.emit_parallel_step_audit(
                    chain_state,
                    step_config,
                    step_idx,
                    "chain_step_completed",
                    &parent_result,
                    parent_duration,
                    parent_audit_payload.as_ref(),
                    None,
                )
                .await;
                self.emit_chain_terminal_audit(chain_state, "chain_completed")
                    .await;
                self.emit_stream_event(StreamEvent {
                    id: uuid::Uuid::now_v7().to_string(),
                    timestamp: now,
                    event_type: StreamEventType::ChainStepCompleted {
                        chain_id: chain_id.to_string(),
                        step_name: step_config.name.clone(),
                        step_index: step_idx,
                        success: true,
                        next_step: None,
                    },
                    namespace: namespace.to_string(),
                    tenant: tenant.to_string(),
                    action_type: Some(chain_step_action_type(step_config)),
                    action_id: Some(chain_state.origin_action.id.to_string()),
                });
                self.emit_stream_event(StreamEvent {
                    id: uuid::Uuid::now_v7().to_string(),
                    timestamp: now,
                    event_type: StreamEventType::ChainCompleted {
                        chain_id: chain_id.to_string(),
                        status: "completed".to_string(),
                        execution_path: chain_state.execution_path.clone(),
                    },
                    namespace: namespace.to_string(),
                    tenant: tenant.to_string(),
                    action_type: Some(chain_state.chain_name.clone()),
                    action_id: Some(chain_state.origin_action.id.to_string()),
                });
                info!(chain_id = %chain_id, "chain completed successfully");
            }
        } else {
            // --- Phase 1.3: Respect parent step on_failure policy ---
            let step_policy = step_config
                .on_failure
                .as_ref()
                .unwrap_or(&acteon_core::chain::StepFailurePolicy::Abort);

            match step_policy {
                acteon_core::chain::StepFailurePolicy::Abort => {
                    chain_state.status = ChainStatus::Failed;
                    chain_state.updated_at = now;
                    self.persist_chain_state(chain_key, chain_state, self.completed_chain_ttl)
                        .await?;
                    self.cleanup_pending_chain(namespace, tenant, chain_id)
                        .await?;
                    self.metrics.increment_chains_failed();
                    self.emit_parallel_step_audit(
                        chain_state,
                        step_config,
                        step_idx,
                        "chain_step_failed",
                        &parent_result,
                        parent_duration,
                        parent_audit_payload.as_ref(),
                        None,
                    )
                    .await;
                    self.emit_chain_terminal_audit(chain_state, "chain_failed")
                        .await;
                    self.emit_stream_event(StreamEvent {
                        id: uuid::Uuid::now_v7().to_string(),
                        timestamp: now,
                        event_type: StreamEventType::ChainStepCompleted {
                            chain_id: chain_id.to_string(),
                            step_name: step_config.name.clone(),
                            step_index: step_idx,
                            success: false,
                            next_step: None,
                        },
                        namespace: namespace.to_string(),
                        tenant: tenant.to_string(),
                        action_type: Some(chain_step_action_type(step_config)),
                        action_id: Some(chain_state.origin_action.id.to_string()),
                    });
                    self.emit_stream_event(StreamEvent {
                        id: uuid::Uuid::now_v7().to_string(),
                        timestamp: now,
                        event_type: StreamEventType::ChainCompleted {
                            chain_id: chain_id.to_string(),
                            status: "failed".to_string(),
                            execution_path: chain_state.execution_path.clone(),
                        },
                        namespace: namespace.to_string(),
                        tenant: tenant.to_string(),
                        action_type: Some(chain_state.chain_name.clone()),
                        action_id: Some(chain_state.origin_action.id.to_string()),
                    });
                    warn!(
                        chain_id = %chain_id,
                        step = %step_config.name,
                        "parallel step failed, aborting"
                    );
                }
                acteon_core::chain::StepFailurePolicy::Skip => {
                    let next_step_idx = Self::resolve_next_step(
                        chain_config,
                        step_idx,
                        &parent_result,
                        step_index_map,
                    );

                    if let Some(next_idx) = next_step_idx {
                        chain_state.current_step = next_idx;
                        chain_state.updated_at = now;
                        chain_state
                            .execution_path
                            .push(chain_config.steps[next_idx].name.clone());
                        self.persist_chain_state(chain_key, chain_state, None)
                            .await?;
                        let ready_at = chain_config.steps[next_idx]
                            .delay_seconds
                            .map_or(0, |d| now.timestamp_millis() + (d.cast_signed() * 1000));
                        self.state.index_chain_ready(pending_key, ready_at).await?;
                        self.emit_parallel_step_audit(
                            chain_state,
                            step_config,
                            step_idx,
                            "chain_step_skipped",
                            &parent_result,
                            parent_duration,
                            parent_audit_payload.as_ref(),
                            None,
                        )
                        .await;
                        self.emit_stream_event(StreamEvent {
                            id: uuid::Uuid::now_v7().to_string(),
                            timestamp: now,
                            event_type: StreamEventType::ChainStepCompleted {
                                chain_id: chain_id.to_string(),
                                step_name: step_config.name.clone(),
                                step_index: step_idx,
                                success: false,
                                next_step: Some(chain_config.steps[next_idx].name.clone()),
                            },
                            namespace: namespace.to_string(),
                            tenant: tenant.to_string(),
                            action_type: Some(chain_step_action_type(step_config)),
                            action_id: Some(chain_state.origin_action.id.to_string()),
                        });
                    } else {
                        chain_state.status = ChainStatus::Completed;
                        chain_state.updated_at = now;
                        self.persist_chain_state(chain_key, chain_state, self.completed_chain_ttl)
                            .await?;
                        self.cleanup_pending_chain(namespace, tenant, chain_id)
                            .await?;
                        self.metrics.increment_chains_completed();
                        self.emit_parallel_step_audit(
                            chain_state,
                            step_config,
                            step_idx,
                            "chain_step_skipped",
                            &parent_result,
                            parent_duration,
                            parent_audit_payload.as_ref(),
                            None,
                        )
                        .await;
                        self.emit_chain_terminal_audit(chain_state, "chain_completed")
                            .await;
                        self.emit_stream_event(StreamEvent {
                            id: uuid::Uuid::now_v7().to_string(),
                            timestamp: now,
                            event_type: StreamEventType::ChainStepCompleted {
                                chain_id: chain_id.to_string(),
                                step_name: step_config.name.clone(),
                                step_index: step_idx,
                                success: false,
                                next_step: None,
                            },
                            namespace: namespace.to_string(),
                            tenant: tenant.to_string(),
                            action_type: Some(chain_step_action_type(step_config)),
                            action_id: Some(chain_state.origin_action.id.to_string()),
                        });
                        self.emit_stream_event(StreamEvent {
                            id: uuid::Uuid::now_v7().to_string(),
                            timestamp: now,
                            event_type: StreamEventType::ChainCompleted {
                                chain_id: chain_id.to_string(),
                                status: "completed".to_string(),
                                execution_path: chain_state.execution_path.clone(),
                            },
                            namespace: namespace.to_string(),
                            tenant: tenant.to_string(),
                            action_type: Some(chain_state.chain_name.clone()),
                            action_id: Some(chain_state.origin_action.id.to_string()),
                        });
                    }
                }
                acteon_core::chain::StepFailurePolicy::Dlq => {
                    // Push a synthetic action representing the parallel step to the DLQ.
                    if let Some(ref dlq) = self.dlq {
                        let dlq_action = Action::new(
                            namespace,
                            tenant,
                            step_config.provider.as_str(),
                            &step_config.action_type,
                            parent_result
                                .response_body
                                .clone()
                                .unwrap_or(serde_json::Value::Null),
                        );
                        if dlq
                            .push(
                                dlq_action,
                                parent_result.error.clone().unwrap_or_default(),
                                1,
                            )
                            .await
                            .is_err()
                        {
                            tracing::error!(
                                "failed action was not retained in dead-letter storage"
                            );
                        }
                    }
                    chain_state.status = ChainStatus::Failed;
                    chain_state.updated_at = now;
                    self.persist_chain_state(chain_key, chain_state, self.completed_chain_ttl)
                        .await?;
                    self.cleanup_pending_chain(namespace, tenant, chain_id)
                        .await?;
                    self.metrics.increment_chains_failed();
                    self.emit_parallel_step_audit(
                        chain_state,
                        step_config,
                        step_idx,
                        "chain_step_failed",
                        &parent_result,
                        parent_duration,
                        parent_audit_payload.as_ref(),
                        None,
                    )
                    .await;
                    self.emit_chain_terminal_audit(chain_state, "chain_failed")
                        .await;
                    self.emit_stream_event(StreamEvent {
                        id: uuid::Uuid::now_v7().to_string(),
                        timestamp: now,
                        event_type: StreamEventType::ChainStepCompleted {
                            chain_id: chain_id.to_string(),
                            step_name: step_config.name.clone(),
                            step_index: step_idx,
                            success: false,
                            next_step: None,
                        },
                        namespace: namespace.to_string(),
                        tenant: tenant.to_string(),
                        action_type: Some(chain_step_action_type(step_config)),
                        action_id: Some(chain_state.origin_action.id.to_string()),
                    });
                    self.emit_stream_event(StreamEvent {
                        id: uuid::Uuid::now_v7().to_string(),
                        timestamp: now,
                        event_type: StreamEventType::ChainCompleted {
                            chain_id: chain_id.to_string(),
                            status: "failed".to_string(),
                            execution_path: chain_state.execution_path.clone(),
                        },
                        namespace: namespace.to_string(),
                        tenant: tenant.to_string(),
                        action_type: Some(chain_state.chain_name.clone()),
                        action_id: Some(chain_state.origin_action.id.to_string()),
                    });
                }
            }
        }

        // Clean up dedup keys after results have been persisted.
        for key in &sub_dedup_keys {
            let _ = self.state.delete(key).await;
        }

        guard
            .release()
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
        Ok(())
    }

    /// Execute a group of parallel sub-step futures according to join and failure policies.
    ///
    /// - `All` + `FailFast`: runs all concurrently, but short-circuits on the first failure
    ///   (remaining futures are dropped/cancelled).
    /// - `All` + `BestEffort`: runs all concurrently, collects all results regardless of failures.
    /// - `Any`: returns as soon as the first success arrives (remaining futures are cancelled).
    ///
    /// When `max_concurrency` is `Some(n)`, at most `n` sub-steps execute at a time
    /// (bounded via `buffer_unordered`).
    async fn execute_parallel_group<F>(
        &self,
        futures: Vec<F>,
        join_policy: &acteon_core::chain::ParallelJoinPolicy,
        failure_policy: &acteon_core::chain::ParallelFailurePolicy,
        max_concurrency: Option<usize>,
    ) -> Vec<(String, ActionOutcome, Duration)>
    where
        F: std::future::Future<Output = (String, ActionOutcome, Duration)> + Send,
    {
        use acteon_core::chain::{ParallelFailurePolicy, ParallelJoinPolicy};
        use futures::stream::StreamExt;

        let concurrency = max_concurrency.unwrap_or(futures.len()).max(1);

        if self.provider_execution.requires_authority() {
            let mut work = futures.into_iter();
            let mut results = Vec::new();
            loop {
                let wave: Vec<_> = work.by_ref().take(concurrency).collect();
                if wave.is_empty() {
                    break;
                }
                let completed = futures::future::join_all(wave).await;
                let stop = (matches!(join_policy, ParallelJoinPolicy::Any)
                    && completed
                        .iter()
                        .any(|(_, outcome, _)| matches!(outcome, ActionOutcome::Executed(_))))
                    || (matches!(failure_policy, ParallelFailurePolicy::FailFast)
                        && completed
                            .iter()
                            .any(|(_, outcome, _)| matches!(outcome, ActionOutcome::Failed(_))));
                results.extend(completed);
                if stop {
                    break;
                }
            }
            return results;
        }

        match (join_policy, failure_policy) {
            (
                ParallelJoinPolicy::All,
                ParallelFailurePolicy::BestEffort | ParallelFailurePolicy::FailFast,
            ) => {
                let is_fail_fast = matches!(failure_policy, ParallelFailurePolicy::FailFast);
                let mut stream = futures::stream::iter(futures).buffer_unordered(concurrency);
                let mut results = Vec::new();

                while let Some(result) = stream.next().await {
                    let failed = matches!(&result.1, ActionOutcome::Failed(_));
                    results.push(result);
                    if is_fail_fast && failed {
                        break;
                    }
                }
                results
            }
            (ParallelJoinPolicy::Any, _) => {
                let mut stream = futures::stream::iter(futures).buffer_unordered(concurrency);
                let mut results = Vec::new();

                while let Some(result) = stream.next().await {
                    let succeeded = matches!(&result.1, ActionOutcome::Executed(_));
                    results.push(result);
                    if succeeded {
                        break;
                    }
                }
                results
            }
        }
    }

    /// Start a sub-chain as a child of the given parent chain.
    ///
    /// Creates a new `ChainState` for the child, links it to the parent, and
    /// persists both. Returns the child chain ID.
    #[allow(clippy::too_many_lines)]
    async fn start_sub_chain(
        &self,
        parent: &mut ChainState,
        step_idx: usize,
        sub_chain_name: &str,
    ) -> Result<String, GatewayError> {
        let sub_config = self.chain_domain.get(sub_chain_name).ok_or_else(|| {
            GatewayError::ChainError(format!(
                "sub-chain configuration not found: {sub_chain_name}"
            ))
        })?;

        if sub_config.steps.is_empty() {
            return Err(GatewayError::ChainError(format!(
                "sub-chain '{sub_chain_name}' has no steps"
            )));
        }

        let admission = StateKey::new(
            parent.namespace.as_str(),
            parent.tenant.as_str(),
            KeyKind::Custom(crate::execution::CHAIN_CHILD_ADMISSION_KIND.into()),
            format!("{}:{step_idx}", parent.chain_id),
        );
        let proposed_child_id = uuid::Uuid::new_v4().to_string();
        let child_id = if self
            .state
            .check_and_set(&admission, &proposed_child_id, None)
            .await?
        {
            proposed_child_id
        } else {
            self.state.get(&admission).await?.ok_or_else(|| {
                GatewayError::ChainError(
                    "child admission receipt disappeared during recovery".into(),
                )
            })?
        };
        if let Some(existing) = self
            .get_chain_status(&parent.namespace, &parent.tenant, &child_id)
            .await?
        {
            if !parent.child_chain_ids.contains(&child_id) {
                parent.child_chain_ids.push(child_id.clone());
            }
            return Ok(existing.chain_id);
        }
        let now = self.clock.now();
        let total_steps = sub_config.steps.len();
        let first_step = sub_config.steps[0].name.clone();

        // Child timeout: min(parent remaining, sub-chain own timeout).
        #[allow(clippy::cast_possible_wrap)]
        let child_timeout = sub_config
            .timeout_seconds
            .map(|secs| now + chrono::Duration::seconds(secs as i64));
        let expires_at = match (parent.expires_at, child_timeout) {
            (Some(p), Some(c)) => Some(p.min(c)),
            (Some(p), None) => Some(p),
            (None, Some(c)) => Some(c),
            (None, None) => None,
        };

        let mut child_state = ChainState {
            state_version: None,
            history_retention: None,
            chain_id: child_id.clone(),
            chain_name: sub_chain_name.to_owned(),
            origin_action: parent.origin_action.clone(),
            current_step: 0,
            total_steps,
            status: ChainStatus::Running,
            terminal_outcome: None,
            step_results: vec![None; total_steps],
            started_at: now,
            updated_at: now,
            expires_at,
            namespace: parent.namespace.clone(),
            tenant: parent.tenant.clone(),
            cancel_reason: None,
            cancelled_by: None,
            cancellation_handoff: None,
            execution_path: vec![first_step],
            parent_chain_id: Some(parent.chain_id.clone()),
            parent_step_index: Some(step_idx),
            child_chain_ids: Vec::new(),
            task_id: None,
            parallel_state: None,
            parallel_sub_results: HashMap::new(),
            step_attempts: vec![0; total_steps],
            step_history: vec![Vec::new(); total_steps],
            // Sub-chains inherit the originating caller for audit attribution.
            caller: parent.caller.clone(),
            chain_version: sub_config.version,
            config_snapshot: None,
            dispatch_receipt_id: None,
            search_attributes: parent.search_attributes.clone(),
            wait_state: None,
        };

        self.pin_chain_definition(&parent.namespace, &parent.tenant, &sub_config)
            .await?;

        self.append_execution_history(
            &parent.namespace,
            &parent.tenant,
            &child_id,
            ExecutionEventType::ExecutionStarted {
                name: sub_chain_name.to_owned(),
                version: sub_config.version,
                input: parent.origin_action.payload.clone(),
            },
            None,
        )
        .await;
        self.append_execution_history(
            &parent.namespace,
            &parent.tenant,
            &parent.chain_id,
            ExecutionEventType::ChildStarted {
                child_id: child_id.clone(),
                name: sub_chain_name.to_owned(),
            },
            None,
        )
        .await;

        // Persist child chain state.
        let child_key = StateKey::new(
            parent.namespace.as_str(),
            parent.tenant.as_str(),
            KeyKind::Chain,
            &child_id,
        );
        self.persist_chain_state(&child_key, &mut child_state, None)
            .await?;

        // Index child chain for processing.
        let child_pending_key = StateKey::new(
            parent.namespace.as_str(),
            parent.tenant.as_str(),
            KeyKind::PendingChains,
            &child_id,
        );
        let pending_val = serde_json::json!({
            "chain_id": &child_id,
            "chain_name": sub_chain_name,
            "started_at": now.to_rfc3339(),
            "parent_chain_id": parent.chain_id,
        });
        self.state
            .set(&child_pending_key, &pending_val.to_string(), None)
            .await?;
        let ready_at = sub_config.steps[0]
            .delay_seconds
            .map_or(0, |d| now.timestamp_millis() + (d.cast_signed() * 1000));
        self.state
            .index_chain_ready(&child_pending_key, ready_at)
            .await?;

        // Link child to parent.
        parent.child_chain_ids.push(child_id.clone());

        self.metrics.increment_chains_started();

        info!(
            parent_chain_id = %parent.chain_id,
            child_chain_id = %child_id,
            sub_chain = %sub_chain_name,
            total_steps = total_steps,
            "sub-chain execution started"
        );

        Ok(child_id)
    }

    /// Extract the result from a completed sub-chain to use as the parent
    /// step's result.
    fn extract_sub_chain_result(&self, sub_chain_name: &str, child: &ChainState) -> StepResult {
        // Find the last completed step in the child's execution path.
        let last_result = child
            .execution_path
            .iter()
            .rev()
            .find_map(|step_name| {
                child
                    .step_results
                    .iter()
                    .flatten()
                    .find(|r| r.step_name == *step_name)
            })
            .or_else(|| child.step_results.iter().flatten().last());

        match last_result {
            Some(child_result) => StepResult {
                step_name: format!("sub_chain:{sub_chain_name}"),
                success: child_result.success,
                response_body: child_result.response_body.clone(),
                error: child_result.error.clone(),
                completed_at: child_result.completed_at,
                attempt: None,
                started_at: None,
            },
            None => StepResult {
                step_name: format!("sub_chain:{sub_chain_name}"),
                success: true,
                response_body: None,
                error: None,
                completed_at: self.clock.now(),
                attempt: None,
                started_at: None,
            },
        }
    }

    /// Build a DAG visualization for a chain configuration, optionally enriched
    /// with runtime state from a running or completed chain execution.
    #[allow(clippy::too_many_lines)]
    pub fn build_chain_dag<'a>(
        &'a self,
        chain_name: &'a str,
        chain_state: Option<&'a ChainState>,
        depth: usize,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<acteon_core::DagResponse, GatewayError>>
                + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            const MAX_DEPTH: usize = 10;
            if depth > MAX_DEPTH {
                return Err(GatewayError::ChainError(format!(
                    "sub-chain DAG depth exceeds maximum of {MAX_DEPTH}"
                )));
            }

            // Instance DAGs render the definition the execution actually
            // runs against; definition DAGs use the live registry.
            let pinned = match chain_state {
                Some(state) => self.execution_config(state).await?,
                None => None,
            };
            let chain_config = match pinned {
                Some(config) => config,
                None => self.chain_domain.get(chain_name).ok_or_else(|| {
                    GatewayError::ChainError(format!(
                        "chain configuration not found for DAG: {chain_name}"
                    ))
                })?,
            };

            let mut nodes = Vec::new();
            let mut edges = Vec::new();
            let execution_path = chain_state
                .map(|s| s.execution_path.clone())
                .unwrap_or_default();
            let execution_path_set: std::collections::HashSet<&str> =
                execution_path.iter().map(String::as_str).collect();

            for (i, step) in chain_config.steps.iter().enumerate() {
                let step_status = chain_state.map(|s| {
                    // `step_results` is sized to the chain's ORIGINAL length; if
                    // the definition has since grown, `i` can exceed it. Use
                    // `.get` so a not-yet-recorded step reads as pending rather
                    // than panicking (reachable via the public DAG endpoints).
                    if let Some(result) = s.step_results.get(i).and_then(Option::as_ref) {
                        if result.success {
                            "completed".to_string()
                        } else {
                            "failed".to_string()
                        }
                    } else if s.current_step == i
                        && (s.status == ChainStatus::Running
                            || s.status == ChainStatus::WaitingSubChain
                            || s.status == ChainStatus::WaitingParallel)
                    {
                        if matches!(step.kind(), StepKind::SubChain(_))
                            && s.status == ChainStatus::WaitingSubChain
                        {
                            "waiting_sub_chain".to_string()
                        } else if matches!(step.kind(), StepKind::Parallel(_))
                            && s.status == ChainStatus::WaitingParallel
                        {
                            "waiting_parallel".to_string()
                        } else {
                            "running".to_string()
                        }
                    } else {
                        "pending".to_string()
                    }
                });

                // Provider steps keep the legacy `"step"` node type; the
                // other kinds use their definition-field label, giving the
                // DAG distinct timer / wait_for_signal / worker nodes.
                let (node_type, sub_chain_name) = match step.kind() {
                    StepKind::Provider => ("step".to_string(), None),
                    StepKind::SubChain(name) => {
                        (step.kind().label().to_string(), Some(name.to_string()))
                    }
                    kind => (kind.label().to_string(), None),
                };

                // For sub-chain steps, recurse into the sub-chain definition.
                // If a child chain exists at runtime, use its state; otherwise show
                // the definition-only structure so the hierarchy is always visible.
                let mut child_chain_id = None;
                let mut children = None;
                if let StepKind::SubChain(sub_name) = step.kind() {
                    if let Some(state) = chain_state {
                        if let Ok(Some(child_state)) =
                            self.find_child_chain_for_step(state, sub_name, i).await
                        {
                            child_chain_id = Some(child_state.chain_id.clone());
                            if let Ok(child_dag) = self
                                .build_chain_dag(sub_name, Some(&child_state), depth + 1)
                                .await
                            {
                                children = Some(Box::new(child_dag));
                            }
                        } else if let Ok(child_dag) =
                            self.build_chain_dag(sub_name, None, depth + 1).await
                        {
                            // No child chain spawned yet — show definition structure.
                            children = Some(Box::new(child_dag));
                        }
                    } else if let Ok(child_dag) =
                        self.build_chain_dag(sub_name, None, depth + 1).await
                    {
                        children = Some(Box::new(child_dag));
                    }
                }

                // Build parallel child DagNodes if this is a parallel step.
                let (parallel_children, parallel_join) =
                    if let StepKind::Parallel(group) = step.kind() {
                        let p_children: Vec<acteon_core::DagNode> = group
                            .steps
                            .iter()
                            .map(|sub_step| {
                                let sub_status = chain_state.and_then(|s| {
                                    s.parallel_sub_results.get(&sub_step.name).map(|r| {
                                        if r.success {
                                            "completed".to_string()
                                        } else {
                                            "failed".to_string()
                                        }
                                    })
                                });
                                acteon_core::DagNode {
                                    name: sub_step.name.clone(),
                                    node_type: "step".to_string(),
                                    provider: if sub_step.provider.is_empty() {
                                        None
                                    } else {
                                        Some(sub_step.provider.clone())
                                    },
                                    action_type: if sub_step.action_type.is_empty() {
                                        None
                                    } else {
                                        Some(sub_step.action_type.clone())
                                    },
                                    sub_chain_name: None,
                                    status: sub_status,
                                    child_chain_id: None,
                                    children: None,
                                    parallel_children: None,
                                    parallel_join: None,
                                    attempt: None,
                                    max_retries: None,
                                }
                            })
                            .collect();
                        let join_str = match group.join {
                            acteon_core::chain::ParallelJoinPolicy::All => "all",
                            acteon_core::chain::ParallelJoinPolicy::Any => "any",
                        };
                        (Some(p_children), Some(join_str.to_string()))
                    } else {
                        (None, None)
                    };

                // Retry metadata from config + runtime state.
                let attempt = chain_state
                    .and_then(|s| s.step_attempts.get(i).copied())
                    .filter(|&a| a > 0);
                let max_retries = step.retry.as_ref().map(|r| r.max_retries);

                nodes.push(acteon_core::DagNode {
                    name: step.name.clone(),
                    node_type,
                    provider: match step.kind() {
                        StepKind::Dispatch(dispatch) => Some(dispatch.provider.clone()),
                        _ if step.provider.is_empty() => None,
                        _ => Some(step.provider.clone()),
                    },
                    action_type: match step.kind() {
                        StepKind::Dispatch(dispatch) => Some(dispatch.action_type.clone()),
                        _ if step.action_type.is_empty() => None,
                        _ => Some(step.action_type.clone()),
                    },
                    sub_chain_name,
                    status: step_status,
                    child_chain_id,
                    children,
                    parallel_children,
                    parallel_join,
                    attempt,
                    max_retries,
                });

                // Build edges: sequential edge to next step.
                if !step.has_branches() && i + 1 < chain_config.steps.len() {
                    let source = &step.name;
                    let target = &chain_config.steps[i + 1].name;
                    let on_path = execution_path_set.contains(source.as_str())
                        && execution_path_set.contains(target.as_str())
                        && is_adjacent_in_path(&execution_path, source, target);
                    edges.push(acteon_core::DagEdge {
                        source: source.clone(),
                        target: target.clone(),
                        label: None,
                        on_execution_path: on_path,
                    });
                }

                // Build edges for branches.
                for branch in &step.branches {
                    let label = format!(
                        "{} {:?} {}",
                        branch.field,
                        branch.operator,
                        branch
                            .value
                            .as_ref()
                            .map_or_else(String::new, std::string::ToString::to_string)
                    );
                    let on_path = execution_path_set.contains(step.name.as_str())
                        && execution_path_set.contains(branch.target.as_str())
                        && is_adjacent_in_path(&execution_path, &step.name, &branch.target);
                    edges.push(acteon_core::DagEdge {
                        source: step.name.clone(),
                        target: branch.target.clone(),
                        label: Some(label),
                        on_execution_path: on_path,
                    });
                }

                // Default next edge.
                if let Some(ref default_next) = step.default_next {
                    let on_path = execution_path_set.contains(step.name.as_str())
                        && execution_path_set.contains(default_next.as_str())
                        && is_adjacent_in_path(&execution_path, &step.name, default_next);
                    edges.push(acteon_core::DagEdge {
                        source: step.name.clone(),
                        target: default_next.clone(),
                        label: Some("default".to_string()),
                        on_execution_path: on_path,
                    });
                }
            }

            let status_str = chain_state.map(|s| match s.status {
                ChainStatus::Running => "running".to_string(),
                ChainStatus::Completed => "completed".to_string(),
                ChainStatus::Failed => "failed".to_string(),
                ChainStatus::Cancelled => "cancelled".to_string(),
                ChainStatus::TimedOut => "timed_out".to_string(),
                ChainStatus::WaitingSubChain => "waiting_sub_chain".to_string(),
                ChainStatus::WaitingParallel => "waiting_parallel".to_string(),
                ChainStatus::WaitingTimer => "waiting_timer".to_string(),
                ChainStatus::WaitingSignal => "waiting_signal".to_string(),
                ChainStatus::WaitingWorker => "waiting_worker".to_string(),
                ChainStatus::WaitingProvider => "waiting_provider".to_string(),
            });

            Ok(acteon_core::DagResponse {
                chain_name: chain_name.to_string(),
                chain_id: chain_state.map(|s| s.chain_id.clone()),
                status: status_str,
                nodes,
                edges,
                execution_path,
            })
        }) // end Box::pin(async move { ... })
    }

    /// Persist chain state to the state store.
    ///
    /// When `ttl` is `Some`, the record will expire after the given duration.
    /// Use this for terminal chain states (completed, failed, cancelled, timed out)
    /// so they are automatically cleaned up.
    pub(crate) async fn persist_chain_state(
        &self,
        chain_key: &StateKey,
        chain_state: &mut ChainState,
        ttl: Option<Duration>,
    ) -> Result<(), GatewayError> {
        // Never expire an admitted execution independently of its receipt:
        // a lost receipt acknowledgement must not recreate a completed chain.
        let ttl = if chain_state.dispatch_receipt_id.is_some() {
            None
        } else {
            ttl
        };
        if let Some(ttl) = ttl.filter(|_| !chain_state.status.is_active()) {
            let proposed = crate::execution::retention::prepare_marker(self.clock.now(), ttl)?;
            if let Some(marker) = &mut chain_state.history_retention {
                if proposed.expires_at > marker.expires_at {
                    marker.expires_at = proposed.expires_at;
                    marker.high_water = None;
                    marker.applied = false;
                }
            } else {
                chain_state.history_retention = Some(proposed);
            }
        } else {
            chain_state.history_retention = None;
        }
        // A prepared terminal record is the recovery anchor. Native expiry is
        // only installed with the applied marker after its intent is durable.
        let ttl = chain_state
            .history_retention
            .as_ref()
            .filter(|marker| marker.applied)
            .map(|marker| crate::execution::retention::remaining(marker, self.clock.now()));
        let json = serde_json::to_string(chain_state).map_err(|e| {
            GatewayError::ChainError(format!("failed to serialize chain state: {e}"))
        })?;
        let encrypted = self.encrypt_state_value(&json)?;
        let version = if let Some(version) = chain_state.state_version {
            if self
                .state
                .compare_and_swap(chain_key, version, &encrypted, ttl)
                .await?
                != acteon_state::CasResult::Ok
            {
                return Err(GatewayError::ChainError(
                    "chain changed during update".into(),
                ));
            }
            version + 1
        } else {
            if !self.state.check_and_set(chain_key, &encrypted, ttl).await? {
                return Err(GatewayError::ChainError(
                    "chain execution already exists".into(),
                ));
            }
            1
        };
        chain_state.state_version = Some(version);
        if let Err(error) = self.finish_chain_history_retention(chain_state).await {
            warn!(%error, chain_id = %chain_state.chain_id,
                "terminal state committed; history expiry handoff remains pending");
        }
        if let Err(error) = Box::pin(self.repair_execution_listing_index(chain_state)).await {
            warn!(%error, chain_id = %chain_state.chain_id,
                "execution listing projection deferred to canonical sweep");
        }
        if let Err(error) = Box::pin(self.repair_chain_child_index(chain_state)).await {
            warn!(%error, chain_id = %chain_state.chain_id,
                "child-chain projection deferred to canonical sweep");
        }
        // Canonical state has committed. A failed secondary ticket write must
        // not misreport that mutation as rolled back; bounded canonical repair
        // recovers this crash/error gap. Each ticket generation is immutable.
        if let Err(error) = crate::execution::recovery::CHAIN_REPAIR_QUEUE
            .enqueue(
                self.state.as_ref(),
                chain_key.clone(),
                chain_state.state_version.unwrap_or(version),
                self.clock.now().timestamp_millis(),
            )
            .await
        {
            warn!(%error, chain_id = %chain_state.chain_id,
                "chain repair ticket deferred to canonical sweep");
        }
        Ok(())
    }

    /// Remove a chain from the pending chains index.
    pub(crate) async fn cleanup_pending_chain(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
    ) -> Result<(), GatewayError> {
        let pending_key = StateKey::new(namespace, tenant, KeyKind::PendingChains, chain_id);
        let _ = self.state.delete(&pending_key).await;
        let _ = self.state.remove_chain_ready_index(&pending_key).await;
        // A terminal state write and discovery cleanup are separate records.
        // If a reset wins after the terminal persist while this cleanup is
        // delayed, deleting blindly here would orphan the reset. Reload the
        // authoritative row after both deletions and rebuild its discovery
        // when it became active in the gap. A later reset writes its own
        // discovery after this check, so either ordering keeps it visible.
        if let Ok(Some(current)) = self.get_chain_status(namespace, tenant, chain_id).await
            && current.status.is_active()
            && let Err(error) = self.repair_chain_discovery(&current).await
        {
            warn!(%error, %chain_id, "active chain discovery repair after terminal cleanup failed");
        }
        Ok(())
    }

    /// Emit a step-level audit record for a chain step event.
    ///
    /// For parallel parent and sub-step audits, use
    /// [`emit_parallel_step_audit`] instead — it enriches the record with
    /// parallel-specific metadata (join policy, parent step name, sub-step
    /// results).
    #[allow(clippy::too_many_arguments)]
    async fn emit_chain_step_audit(
        &self,
        chain_state: &ChainState,
        step_config: &ChainStepConfig,
        step_idx: usize,
        outcome: &str,
        step_result: &StepResult,
        step_duration: std::time::Duration,
        step_payload: Option<&serde_json::Value>,
    ) {
        // Mirror the step transition into the execution history log so the
        // per-execution timeline is complete (parallel sub-steps are
        // excluded to bound event volume; their results live in the audit
        // trail and `parallel_sub_results`).
        let attempt = step_result.attempt.unwrap_or(0);
        let history_event = match outcome {
            "chain_step_completed" => Some(ExecutionEventType::StepCompleted {
                step_name: step_config.name.clone(),
                step_index: step_idx,
                attempt,
            }),
            "chain_step_failed" | "chain_step_quota_exceeded" | "chain_step_timed_out" => {
                Some(ExecutionEventType::StepFailed {
                    step_name: step_config.name.clone(),
                    step_index: step_idx,
                    attempt,
                    error: step_result.error.clone().unwrap_or_default(),
                })
            }
            "chain_step_skipped" => Some(ExecutionEventType::StepSkipped {
                step_name: step_config.name.clone(),
                step_index: step_idx,
                error: step_result.error.clone(),
            }),
            "chain_step_retrying" => Some(ExecutionEventType::StepRetrying {
                step_name: step_config.name.clone(),
                step_index: step_idx,
                attempt,
                error: step_result.error.clone().unwrap_or_default(),
            }),
            _ => None,
        };
        if let Some(event) = history_event {
            self.append_execution_history(
                &chain_state.namespace,
                &chain_state.tenant,
                &chain_state.chain_id,
                event,
                None,
            )
            .await;
        }

        self.emit_chain_step_audit_inner(
            chain_state,
            step_config,
            step_idx,
            outcome,
            step_result,
            step_duration,
            step_payload,
            None,
        )
        .await;
    }

    /// Emit a step-level audit record for a parallel sub-step or parent
    /// parallel step.
    ///
    /// `parent_step_name` identifies this record as a parallel sub-step audit
    /// when `Some`. When `None` and `step_config.is_parallel()`, the record
    /// is identified as a parallel parent step with join policy and sub-step
    /// result summary.
    #[allow(clippy::too_many_arguments)]
    async fn emit_parallel_step_audit(
        &self,
        chain_state: &ChainState,
        step_config: &ChainStepConfig,
        step_idx: usize,
        outcome: &str,
        step_result: &StepResult,
        step_duration: std::time::Duration,
        step_payload: Option<&serde_json::Value>,
        parent_step_name: Option<&str>,
    ) {
        self.emit_chain_step_audit_inner(
            chain_state,
            step_config,
            step_idx,
            outcome,
            step_result,
            step_duration,
            step_payload,
            parent_step_name,
        )
        .await;
    }

    /// Inner implementation shared by [`emit_chain_step_audit`] and
    /// [`emit_parallel_step_audit`].
    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_lines)]
    async fn emit_chain_step_audit_inner(
        &self,
        chain_state: &ChainState,
        step_config: &ChainStepConfig,
        step_idx: usize,
        outcome: &str,
        step_result: &StepResult,
        step_duration: std::time::Duration,
        step_payload: Option<&serde_json::Value>,
        parent_step_name: Option<&str>,
    ) {
        if let Some(ref audit) = self.audit {
            let mut outcome_details = serde_json::json!({
                "step_name": step_config.name,
                "step_index": step_idx,
                "total_steps": chain_state.total_steps,
            });
            if let Some(ref body) = step_result.response_body {
                outcome_details["response_body"] = body.clone();
            }
            if let Some(ref err) = step_result.error {
                outcome_details["error"] = serde_json::Value::String(err.clone());
            }

            // --- Gap 1 & 4: Parallel sub-step identification ---
            if let Some(parent_name) = parent_step_name {
                outcome_details["is_parallel_sub_step"] = serde_json::Value::Bool(true);
                outcome_details["parent_step_name"] =
                    serde_json::Value::String(parent_name.to_owned());
                outcome_details["parent_step_index"] = serde_json::json!(step_idx);
            }

            // --- Gap 2, 4, 5: Parallel parent step identification ---
            // Use "parallel" as provider and step name as action_type, include
            // the join policy, and embed per-sub-step result summary.
            let (provider, action_type) = match step_config.kind() {
                StepKind::Parallel(group) => {
                    outcome_details["is_parallel_step"] = serde_json::Value::Bool(true);
                    let policy_str = match group.join {
                        acteon_core::chain::ParallelJoinPolicy::All => "all",
                        acteon_core::chain::ParallelJoinPolicy::Any => "any",
                    };
                    outcome_details["parallel_join_policy"] =
                        serde_json::Value::String(policy_str.to_owned());

                    // Embed sub-step result summary for self-contained auditing.
                    let sub_results: serde_json::Value = chain_state
                        .parallel_sub_results
                        .iter()
                        .map(|(name, sr)| {
                            let mut v = serde_json::json!({
                                "step_name": name,
                                "success": sr.success,
                                "completed_at": sr.completed_at.to_rfc3339(),
                            });
                            if let Some(ref err) = sr.error {
                                v["error"] = serde_json::Value::String(err.clone());
                            }
                            v
                        })
                        .collect();
                    outcome_details["parallel_sub_step_results"] = sub_results;
                    ("parallel".to_owned(), step_config.name.clone())
                }
                StepKind::Dispatch(dispatch) => {
                    outcome_details["is_dispatch_step"] = serde_json::Value::Bool(true);
                    outcome_details["dispatch_provider"] =
                        serde_json::Value::String(dispatch.provider.clone());
                    ("dispatch".to_owned(), dispatch.action_type.clone())
                }
                _ => (
                    step_config.provider.clone(),
                    step_config.action_type.clone(),
                ),
            };

            #[allow(clippy::cast_possible_truncation)]
            let dispatched_at = step_result.completed_at
                - chrono::Duration::milliseconds(step_duration.as_millis() as i64);

            #[allow(clippy::cast_possible_wrap)]
            let expires_at = self
                .effective_audit_ttl(&chain_state.namespace, &chain_state.tenant)
                .await
                .map(|secs| dispatched_at + chrono::Duration::seconds(secs as i64));

            let action_payload = if self.audit_store_payload {
                step_payload.cloned()
            } else {
                None
            };

            let record = AuditRecord {
                id: uuid::Uuid::now_v7().to_string(),
                action_id: chain_state.origin_action.id.to_string(),
                chain_id: Some(chain_state.chain_id.clone()),
                namespace: chain_state.namespace.clone(),
                tenant: chain_state.tenant.clone(),
                provider,
                action_type,
                verdict: "chain".to_owned(),
                matched_rule: None,
                outcome: outcome.to_owned(),
                action_payload,
                verdict_details: serde_json::json!({}),
                outcome_details,
                metadata: enrich_audit_metadata(&chain_state.origin_action),
                dispatched_at,
                completed_at: step_result.completed_at,
                duration_ms: u64::try_from(step_duration.as_millis()).unwrap_or(u64::MAX),
                expires_at,
                caller_id: chain_state
                    .caller
                    .as_ref()
                    .map(|c| c.id.clone())
                    .unwrap_or_default(),
                auth_method: chain_state
                    .caller
                    .as_ref()
                    .map(|c| c.auth_method.clone())
                    .unwrap_or_default(),
                record_hash: None,
                previous_hash: None,
                sequence_number: None,
                attachment_metadata: Vec::new(),
                signature: None,
                signer_id: None,
                kid: None,
                canonical_hash: None,
            };

            // Route through `emit_audit_record` so compliance mode
            // (`sync_audit_writes`) makes this durable instead of best-effort.
            self.emit_audit_record(audit, record).await;
        }
    }

    /// Emit a terminal summary audit record for a chain lifecycle event.
    async fn emit_chain_terminal_audit(&self, chain_state: &ChainState, outcome: &str) {
        self.emit_chain_terminal_effects(chain_state, outcome, true)
            .await;
    }

    pub(crate) async fn reconcile_chain_terminal_audit(
        &self,
        chain_state: &ChainState,
        outcome: &str,
    ) {
        self.emit_chain_terminal_effects(chain_state, outcome, false)
            .await;
    }

    #[allow(clippy::too_many_lines)]
    async fn emit_chain_terminal_effects(
        &self,
        chain_state: &ChainState,
        outcome: &str,
        include_history: bool,
    ) {
        // Record the terminal outcome in the execution history. The history
        // key inherits the completed-chain TTL so it expires together with
        // the chain state.
        let terminal_event = Self::terminal_chain_history_event(chain_state, outcome);
        if include_history
            && let Some(event) = terminal_event
            && let Err(error) = self
                .append_chain_terminal_history(chain_state, event, self.completed_chain_ttl)
                .await
        {
            warn!(%error, chain_id = %chain_state.chain_id, "terminal chain history retained for recovery");
        }

        if let Some(ref audit) = self.audit {
            let now = self.clock.now();

            let step_results_json: Vec<serde_json::Value> = chain_state
                .step_results
                .iter()
                .map(|sr| match sr {
                    Some(r) => {
                        let mut v = serde_json::json!({
                            "step_name": r.step_name,
                            "success": r.success,
                            "completed_at": r.completed_at.to_rfc3339(),
                        });
                        if let Some(ref err) = r.error {
                            v["error"] = serde_json::Value::String(err.clone());
                        }
                        v
                    }
                    None => serde_json::Value::Null,
                })
                .collect();

            let status_str = match chain_state.status {
                ChainStatus::Running => "running",
                ChainStatus::Completed => "completed",
                ChainStatus::Failed => "failed",
                ChainStatus::Cancelled => "cancelled",
                ChainStatus::TimedOut => "timed_out",
                ChainStatus::WaitingSubChain => "waiting_sub_chain",
                ChainStatus::WaitingParallel => "waiting_parallel",
                ChainStatus::WaitingTimer => "waiting_timer",
                ChainStatus::WaitingSignal => "waiting_signal",
                ChainStatus::WaitingWorker => "waiting_worker",
                ChainStatus::WaitingProvider => "waiting_provider",
            };

            let mut outcome_details = serde_json::json!({
                "chain_name": chain_state.chain_name,
                "total_steps": chain_state.total_steps,
                "completed_steps": chain_state.step_results.iter().filter(|r| r.is_some()).count(),
                "current_step": chain_state.current_step,
                "status": status_str,
                "cancel_reason": chain_state.cancel_reason,
                "cancelled_by": chain_state.cancelled_by,
                "step_results": step_results_json,
            });
            if !chain_state.execution_path.is_empty() {
                outcome_details["execution_path"] = serde_json::json!(chain_state.execution_path);
            }

            // --- Gap 3 & 6: Include parallel sub-step results breakdown ---
            if !chain_state.parallel_sub_results.is_empty() {
                let sub_results: serde_json::Value = chain_state
                    .parallel_sub_results
                    .iter()
                    .map(|(name, sr)| {
                        let mut v = serde_json::json!({
                            "step_name": name,
                            "success": sr.success,
                            "completed_at": sr.completed_at.to_rfc3339(),
                        });
                        if let Some(ref body) = sr.response_body {
                            v["response_body"] = body.clone();
                        }
                        if let Some(ref err) = sr.error {
                            v["error"] = serde_json::Value::String(err.clone());
                        }
                        v
                    })
                    .collect();
                outcome_details["parallel_sub_results"] = sub_results;
            }

            #[allow(clippy::cast_possible_wrap)]
            let expires_at = self
                .effective_audit_ttl(&chain_state.namespace, &chain_state.tenant)
                .await
                .map(|secs| chain_state.started_at + chrono::Duration::seconds(secs as i64));

            let action_payload = if self.audit_store_payload {
                Some(chain_state.origin_action.payload.clone())
            } else {
                None
            };

            let duration_ms = (now - chain_state.started_at).num_milliseconds();
            #[allow(clippy::cast_sign_loss)]
            let duration_ms = duration_ms.max(0) as u64;

            let record = AuditRecord {
                // One terminal record per chain. Reconciliation uses this
                // stable ID as the durable receipt after an interrupted
                // best-effort audit write.
                id: format!("chain-terminal-{}", chain_state.chain_id),
                action_id: chain_state.origin_action.id.to_string(),
                chain_id: Some(chain_state.chain_id.clone()),
                namespace: chain_state.namespace.clone(),
                tenant: chain_state.tenant.clone(),
                provider: "chain".to_owned(),
                action_type: chain_state.chain_name.clone(),
                verdict: "chain".to_owned(),
                matched_rule: None,
                outcome: outcome.to_owned(),
                action_payload,
                verdict_details: serde_json::json!({}),
                outcome_details,
                metadata: enrich_audit_metadata(&chain_state.origin_action),
                dispatched_at: chain_state.started_at,
                completed_at: now,
                duration_ms,
                expires_at,
                caller_id: chain_state
                    .caller
                    .as_ref()
                    .map(|c| c.id.clone())
                    .unwrap_or_default(),
                auth_method: chain_state
                    .caller
                    .as_ref()
                    .map(|c| c.auth_method.clone())
                    .unwrap_or_default(),
                record_hash: None,
                previous_hash: None,
                sequence_number: None,
                attachment_metadata: Vec::new(),
                signature: None,
                signer_id: None,
                kid: None,
                canonical_hash: None,
            };

            match audit.get_by_id(&record.id).await {
                Ok(Some(_)) => {}
                Ok(None) => {
                    if let Err(error) = audit.record(record).await {
                        warn!(%error, chain_id = %chain_state.chain_id, "terminal chain audit retained for recovery");
                    }
                }
                Err(error) => {
                    warn!(%error, chain_id = %chain_state.chain_id, "terminal chain audit receipt check failed");
                }
            }
        }
    }

    /// Get the current state of a chain execution.
    pub async fn get_chain_status(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
    ) -> Result<Option<ChainState>, GatewayError> {
        let chain_key = StateKey::new(namespace, tenant, KeyKind::Chain, chain_id);
        match self.state.get_versioned(&chain_key).await? {
            Some((raw, version)) => {
                let json = self.decrypt_state_value(&raw)?;
                let mut state: ChainState = serde_json::from_str(&json).map_err(|e| {
                    GatewayError::ChainError(format!("failed to deserialize chain state: {e}"))
                })?;
                if state.namespace != namespace
                    || state.tenant != tenant
                    || state.chain_id != chain_id
                {
                    return Err(GatewayError::ChainError(
                        "chain record scope mismatch".into(),
                    ));
                }
                state.state_version = Some(version);
                Ok(Some(state))
            }
            None => Ok(None),
        }
    }

    /// List one bounded page of chain executions, optionally filtered by status.
    pub async fn list_chains_page(
        &self,
        namespace: &str,
        tenant: &str,
        status_filter: Option<&ChainStatus>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<GatewayListPage<ChainState>, GatewayError> {
        let bounded_limit = limit.clamp(1, 100);
        let deadline = Duration::from_secs(2);
        let page = tokio::time::timeout(
            deadline,
            self.state.scan_keys_page_bounded(
                namespace,
                tenant,
                KeyKind::PendingChains,
                None,
                after,
                bounded_limit,
            ),
        )
        .await
        .map_err(|_| GatewayError::State(acteon_state::StateError::Timeout(deadline)))??;

        let mut chains = Vec::new();
        for (_, val) in &page.entries {
            if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(val)
                && let Some(chain_id) = parsed.get("chain_id").and_then(|v| v.as_str())
                && let Ok(Some(state)) = self.get_chain_status(namespace, tenant, chain_id).await
                && (status_filter.is_none() || status_filter == Some(&state.status))
            {
                chains.push(state);
            }
        }

        Ok(GatewayListPage {
            entries: chains,
            next_cursor: page.next_cursor,
            examined: page.examined,
            index_migration: page.index_migration,
        })
    }

    /// List chain executions, optionally filtered by status.
    ///
    /// Traverses bounded candidate pages (up to 10 pages / 1,000 candidates).
    /// Callers requiring explicit continuation should use [`Self::list_chains_page`].
    pub async fn list_chains(
        &self,
        namespace: &str,
        tenant: &str,
        status_filter: Option<&ChainStatus>,
    ) -> Result<Vec<ChainState>, GatewayError> {
        let mut chains = Vec::new();
        let mut cursor: Option<String> = None;
        let mut data_pages = 0usize;
        let mut migration_hops = 0usize;
        while data_pages < 10 && migration_hops < 256 {
            let page = self
                .list_chains_page(namespace, tenant, status_filter, cursor.as_deref(), 100)
                .await?;
            if page.entries.is_empty() && page.index_migration {
                migration_hops += 1;
            } else {
                data_pages += 1;
                chains.extend(page.entries);
            }
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        Ok(chains)
    }

    /// Cancel a running chain. Sets status to `Cancelled` and removes from pending index.
    ///
    /// After updating the chain state, dispatches a cancel notification through
    /// the gateway pipeline. The notification target is taken from the chain
    /// config's `on_cancel` field, falling back to provider `"webhook"` and
    /// action type `"chain_cancelled"`.
    pub async fn cancel_chain(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        reason: Option<String>,
        cancelled_by: Option<String>,
    ) -> Result<ChainState, GatewayError> {
        Box::pin(self.cancel_chain_with_cascade(
            namespace,
            tenant,
            chain_id,
            reason,
            cancelled_by,
            true,
        ))
        .await
    }

    /// Cancel one canonical row with the same authority fence and durable
    /// notification handoff as the public operation. Background repair disables
    /// the synchronous descendant walk: each child's canonical reverse relation
    /// is independently revisited by the bounded audit, including after restart
    /// or loss of the parent's cached child list.
    #[allow(clippy::too_many_lines)]
    pub(crate) async fn cancel_chain_with_cascade(
        &self,
        namespace: &str,
        tenant: &str,
        chain_id: &str,
        reason: Option<String>,
        cancelled_by: Option<String>,
        cascade: bool,
    ) -> Result<ChainState, GatewayError> {
        let chain_key = StateKey::new(namespace, tenant, KeyKind::Chain, chain_id);

        let lock_name = format!("chain:{chain_id}");
        let guard = self
            .lock
            .acquire(&lock_name, Duration::from_secs(30), Duration::from_secs(5))
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;

        let mut chain_state = self
            .get_chain_status(namespace, tenant, chain_id)
            .await?
            .ok_or_else(|| GatewayError::ChainError(format!("chain not found: {chain_id}")))?;

        if !chain_state.status.is_active() {
            guard
                .release()
                .await
                .map_err(|e| GatewayError::LockFailed(e.to_string()))?;
            return Err(GatewayError::ChainError(format!(
                "chain is not running (status: {:?})",
                chain_state.status
            )));
        }

        // Linearize the authority fence before any worker or workflow projection.
        // A stale worker may retain its loaded state, but cannot register a new
        // effect after this coordinator write. Unknown attempts remain charged.
        if self.provider_execution.requires_authority() {
            let boundary = self.chain_execution.as_ref().ok_or_else(|| {
                GatewayError::ChainError("chain cancellation authority unavailable".into())
            })?;
            let job_id = uuid::Uuid::parse_str(chain_id)
                .map_err(|_| GatewayError::ChainError("invalid chain identity".into()))?;
            boundary
                .cancel_job(namespace, tenant, job_id)
                .await
                .map_err(|_| GatewayError::ChainError("chain cancellation fence refused".into()))?;
        }

        let cancelled_at = self.clock.now();
        // Record notification identity with the terminal transition. A
        // cancelled row without this handoff is legacy state and is never
        // replayed because its earlier side effect cannot be inferred.
        let chain_config = self.execution_config(&chain_state).await.ok().flatten();
        let (notify_provider, notify_action_type) = chain_config
            .as_ref()
            .and_then(|config| config.on_cancel.as_ref())
            .map_or(
                ("webhook".to_owned(), "chain_cancelled".to_owned()),
                |target| (target.provider.clone(), target.action_type.clone()),
            );
        // Stop the work, not just the chain: cancel the outstanding worker
        // task so it cannot execute after the cancellation.
        if let Some(WaitState::Worker { task_id, .. }) = &chain_state.wait_state {
            let task_id = task_id.clone();
            let _ = self.cancel_worker_task(namespace, tenant, &task_id).await;
        }
        chain_state.status = ChainStatus::Cancelled;
        if !matches!(chain_state.wait_state, Some(WaitState::Provider { .. })) {
            chain_state.wait_state = None;
        }
        chain_state.updated_at = cancelled_at;
        chain_state.cancel_reason.clone_from(&reason);
        chain_state.cancelled_by.clone_from(&cancelled_by);
        chain_state.cancellation_handoff = Some(acteon_core::chain::ChainCancellationHandoff {
            delivery_id: uuid::Uuid::new_v4().to_string(),
            provider: notify_provider,
            action_type: notify_action_type,
            lease_token: None,
            lease_expires_at: None,
            completed_at: None,
        });
        self.persist_chain_state(&chain_key, &mut chain_state, self.completed_chain_ttl)
            .await?;
        self.cleanup_pending_chain(namespace, tenant, chain_id)
            .await?;
        self.metrics.increment_chains_cancelled();
        self.emit_chain_terminal_audit(&chain_state, "chain_cancelled")
            .await;
        self.emit_stream_event(StreamEvent {
            id: uuid::Uuid::now_v7().to_string(),
            timestamp: self.clock.now(),
            event_type: StreamEventType::ChainCompleted {
                chain_id: chain_id.to_string(),
                status: "cancelled".to_string(),
                execution_path: chain_state.execution_path.clone(),
            },
            namespace: namespace.to_string(),
            tenant: tenant.to_string(),
            action_type: Some(chain_state.chain_name.clone()),
            action_id: Some(chain_state.origin_action.id.to_string()),
        });

        // Cascade cancellation to running child chains. Include the reverse
        // relation from child primary records: a crash after child creation
        // but before the parent link was persisted must not strand that child.
        let mut child_ids = Vec::new();
        if cascade {
            child_ids.clone_from(&chain_state.child_chain_ids);
            match self.find_child_chain_ids(&chain_state).await {
                Ok(discovered) => {
                    for child_id in discovered {
                        if !child_ids.contains(&child_id) {
                            child_ids.push(child_id);
                        }
                    }
                }
                Err(error) => {
                    warn!(%error, %chain_id, "child cancellation discovery failed; retained links will retry");
                }
            }
            // Persist targeted child work before releasing the parent lock.
            // The slower bounded canonical audit remains the crash-gap repair
            // if an index or ticket write is unavailable.
            for child_id in &child_ids {
                if let Ok(Some(child)) = self.get_chain_status(namespace, tenant, child_id).await
                    && child.status.is_active()
                    && let Err(error) = crate::execution::recovery::CHAIN_REPAIR_QUEUE
                        .enqueue(
                            self.state.as_ref(),
                            StateKey::new(namespace, tenant, KeyKind::Chain, child_id),
                            child.state_version.unwrap_or_default(),
                            cancelled_at.timestamp_millis(),
                        )
                        .await
                {
                    warn!(%error, parent_chain_id = %chain_id, child_chain_id = %child_id,
                        "child cancellation repair ticket deferred to canonical sweep");
                }
            }
        }

        guard
            .release()
            .await
            .map_err(|e| GatewayError::LockFailed(e.to_string()))?;

        for child_id in &child_ids {
            match Box::pin(self.cancel_chain(
                namespace,
                tenant,
                child_id,
                Some(format!("parent chain {chain_id} cancelled")),
                cancelled_by.clone(),
            ))
            .await
            {
                Ok(_) => {
                    debug!(
                        parent_chain_id = %chain_id,
                        child_chain_id = %child_id,
                        "child chain cancelled"
                    );
                }
                Err(e) => {
                    // Child may already be in a terminal state — that's okay.
                    debug!(
                        parent_chain_id = %chain_id,
                        child_chain_id = %child_id,
                        error = %e,
                        "could not cancel child chain (may already be terminal)"
                    );
                }
            }
        }

        info!(chain_id = %chain_id, "chain cancelled");

        Box::pin(self.try_chain_cancellation_handoff(namespace, tenant, chain_id)).await;

        // A2A bridge: project the cancel onto a linked task, if any.
        // `chain_state` is already the post-cancel in-memory state,
        // so no re-read is needed here.
        self.project_chain_to_task(&chain_state).await;

        Ok(chain_state)
    }

    /// Get the full approval record for the given ID.
    pub async fn get_approval_record(
        &self,
        namespace: &str,
        tenant: &str,
        id: &str,
    ) -> Result<Option<ApprovalRecord>, GatewayError> {
        let approval_key = StateKey::new(namespace, tenant, KeyKind::Approval, id);
        match self.state.get(&approval_key).await? {
            Some(raw) => {
                let val = self.decrypt_state_value(&raw)?;
                let record: ApprovalRecord = serde_json::from_str(&val).map_err(|e| {
                    GatewayError::Configuration(format!("corrupt approval record: {e}"))
                })?;
                Ok(Some(record))
            }
            None => Ok(None),
        }
    }

    /// Execute an approved action by namespace, tenant, ID, and HMAC signature.
    ///
    /// Verifies the HMAC signature, atomically claims the approval, re-evaluates
    /// rules (TOCTOU protection), then executes the original action. If any step
    /// after claiming fails, the claim key is released so the approval can be
    /// retried.
    pub async fn execute_approval(
        &self,
        namespace: &str,
        tenant: &str,
        id: &str,
        sig: &str,
        expires_at: i64,
        kid: Option<&str>,
    ) -> Result<ActionOutcome, GatewayError> {
        // 1. Verify HMAC signature (includes expires_at to prevent replay after expiry)
        if !self.verify_approval_sig(namespace, tenant, id, expires_at, sig, kid) {
            return Err(GatewayError::ApprovalNotFound);
        }

        // 1b. Explicit expiry check — do not rely solely on state store
        // TTL enforcement, which may be missing (Postgres) or
        // eventually consistent (DynamoDB). This is the authoritative
        // server-side gate.
        if self.clock.now().timestamp() >= expires_at {
            return Err(GatewayError::ApprovalNotFound);
        }

        self.execute_approval_authenticated(namespace, tenant, id)
            .await
    }

    /// Process an approval after the transport has authenticated the caller and
    /// checked its role, exact context, and operation grants against the record.
    pub async fn execute_approval_authenticated(
        &self,
        namespace: &str,
        tenant: &str,
        id: &str,
    ) -> Result<ActionOutcome, GatewayError> {
        // 2. Atomically claim the approval (first writer wins)
        let claim_key = StateKey::new(namespace, tenant, KeyKind::Approval, format!("{id}:claim"));
        let is_claimed = self
            .state
            .check_and_set(&claim_key, "approved", Some(Duration::from_secs(86400)))
            .await?;
        if !is_claimed {
            return Err(GatewayError::ApprovalAlreadyDecided(
                "concurrent update".into(),
            ));
        }

        // Execute the rest, releasing the claim on failure
        let result = self.execute_approval_inner(namespace, tenant, id).await;
        if result.is_err() {
            let _ = self.state.delete(&claim_key).await;
        }
        result
    }

    /// Inner logic for `execute_approval`, called after the claim is acquired.
    #[allow(clippy::too_many_lines)]
    async fn execute_approval_inner(
        &self,
        namespace: &str,
        tenant: &str,
        id: &str,
    ) -> Result<ActionOutcome, GatewayError> {
        // 3. Read the approval record
        let approval_key = StateKey::new(namespace, tenant, KeyKind::Approval, id);
        let raw = self
            .state
            .get(&approval_key)
            .await?
            .ok_or(GatewayError::ApprovalNotFound)?;
        let val = self.decrypt_state_value(&raw)?;
        let record: ApprovalRecord = serde_json::from_str(&val)
            .map_err(|e| GatewayError::Configuration(format!("corrupt approval record: {e}")))?;

        if record.status != "pending" {
            return Err(GatewayError::ApprovalAlreadyDecided(record.status));
        }
        if self.clock.now() >= record.expires_at {
            return Err(GatewayError::ApprovalNotFound);
        }

        // 4. TOCTOU: re-evaluate rules against the stored action BEFORE
        //    committing the approval. The status flip and the compliance intent
        //    write are ordered *after* this re-eval so that a re-eval failure,
        //    an intent-write failure, or a status-persist failure all leave the
        //    record "pending" — and therefore retryable. Flipping the status to
        //    "approved" first would strand the approval: `execute_approval`
        //    releases the claim on Err, but a retry would then hit the
        //    `status != "pending"` guard above and fail as already-decided. A
        //    transient audit-store outage in compliance mode would otherwise
        //    permanently brick the approval.
        let action = &record.action;
        let mut eval_ctx = EvalContext::new(action, self.state.as_ref(), &self.environment)
            .with_now(self.clock.now());
        if let Some(ref emb) = self.embedding {
            eval_ctx = eval_ctx.with_embedding(Arc::clone(emb));
        }
        if let Some(ref wasm) = self.wasm_runtime {
            eval_ctx = eval_ctx.with_wasm_runtime(Arc::clone(wasm));
        }
        if let Some(tz) = self.default_timezone {
            eval_ctx = eval_ctx.with_timezone(tz);
        }
        let engine = self.rule_snapshot();
        let verdict = engine.evaluate(&eval_ctx).await?;

        // Suppress/Deny refuse execution; every other verdict runs the provider.
        let will_execute = !matches!(&verdict, RuleVerdict::Suppress(_) | RuleVerdict::Deny(_));

        let dispatched_at = self.clock.now();
        let exec_start = self.clock.monotonic();

        // Compliance fail-closed: durably record the INTENT to run this approved
        // action *before* the provider side effect, mirroring single dispatch
        // (step 3f) and chain steps. If it cannot be persisted we abort — nothing
        // executes, so there is no unaudited side effect. Written before the
        // status flip (below) so a failure here keeps the approval retryable.
        if will_execute
            && self.sync_audit_writes()
            && let Some(ref audit) = self.audit
        {
            let intent = build_intent_audit_record(
                format!("{}-intent", uuid::Uuid::now_v7()),
                action,
                &verdict,
                dispatched_at,
                self.effective_audit_ttl(&action.namespace, &action.tenant)
                    .await,
                self.audit_store_payload,
                None,
            );
            if let Err(e) = audit.record(intent).await {
                warn!(error = %e, "approval intent audit write failed — failing closed before execution");
                return Err(GatewayError::AuditWriteFailed(e.to_string()));
            }
        }

        // 5. Commit the approval: flip status -> approved and persist. Only now,
        //    once the intent is durable, so an audit-store outage cannot strand
        //    the approval in an unretryable "approved" state.
        let mut updated = record.clone();
        updated.status = "approved".to_string();
        updated.decided_at = Some(self.clock.now());
        let updated_json = serde_json::to_string(&updated).map_err(|e| {
            GatewayError::Configuration(format!("failed to serialize approval: {e}"))
        })?;
        let updated_encrypted = self.encrypt_state_value(&updated_json)?;
        self.state
            .set(&approval_key, &updated_encrypted, None)
            .await?;

        self.emit_stream_event(StreamEvent {
            id: uuid::Uuid::now_v7().to_string(),
            timestamp: self.clock.now(),
            event_type: StreamEventType::ApprovalResolved {
                approval_id: id.to_string(),
                decision: "approved".to_string(),
            },
            namespace: namespace.to_string(),
            tenant: tenant.to_string(),
            action_type: Some(record.action.action_type.clone()),
            action_id: Some(record.action.id.to_string()),
        });

        let outcome = match &verdict {
            // Rules now suppress/deny => refuse execution
            RuleVerdict::Suppress(rule) | RuleVerdict::Deny(rule) => {
                info!(
                    rule = %rule,
                    "rules changed since approval, action suppressed on re-evaluation"
                );
                ActionOutcome::Suppressed { rule: rule.clone() }
            }
            // Other verdicts (reroute, throttle, modify) => apply them
            RuleVerdict::Reroute {
                rule: _,
                target_provider,
            } => self.handle_reroute(action, target_provider, None).await?,
            RuleVerdict::Throttle {
                rule,
                max_count,
                window_seconds,
            } => {
                self.handle_throttle(action, rule, *max_count, *window_seconds, None)
                    .await?
            }
            RuleVerdict::Modify { rule: _, changes } => {
                let mut modified = action.clone();
                json_patch::merge(&mut modified.payload, changes);
                self.execute_action(&modified, None).await
            }
            // Allow, RequestApproval (human already approved), dedup, state machine, group => execute
            _ => self.execute_action(action, None).await,
        };

        // Durably record the execution OUTCOME. Previously this path emitted no
        // audit record at all, so an approved — and therefore side-effecting —
        // action left no trail. Routed through `emit_audit_record` so it is
        // awaited (durable) in compliance mode and best-effort otherwise.
        if let Some(ref audit) = self.audit {
            let record = build_audit_record(
                self.clock.now(),
                uuid::Uuid::now_v7().to_string(),
                action,
                &verdict,
                &outcome,
                dispatched_at,
                self.clock.monotonic().saturating_sub(exec_start),
                self.effective_audit_ttl(&action.namespace, &action.tenant)
                    .await,
                self.audit_store_payload,
                None,
            );
            self.emit_audit_record(audit, record).await;
        }

        Ok(outcome)
    }

    /// Reject a pending approval by namespace, tenant, ID, and HMAC signature.
    ///
    /// If any step after claiming fails, the claim key is released so the
    /// approval can be retried.
    pub async fn reject_approval(
        &self,
        namespace: &str,
        tenant: &str,
        id: &str,
        sig: &str,
        expires_at: i64,
        kid: Option<&str>,
    ) -> Result<(), GatewayError> {
        // 1. Verify HMAC signature (includes expires_at to prevent replay after expiry)
        if !self.verify_approval_sig(namespace, tenant, id, expires_at, sig, kid) {
            return Err(GatewayError::ApprovalNotFound);
        }

        // 1b. Explicit expiry check — do not rely solely on state store
        // TTL enforcement, which may be missing (Postgres) or
        // eventually consistent (DynamoDB). This is the authoritative
        // server-side gate.
        if self.clock.now().timestamp() >= expires_at {
            return Err(GatewayError::ApprovalNotFound);
        }

        self.reject_approval_authenticated(namespace, tenant, id)
            .await
    }

    /// Process an approval after the transport has authenticated the caller and
    /// checked its role, exact context, and operation grants against the record.
    pub async fn reject_approval_authenticated(
        &self,
        namespace: &str,
        tenant: &str,
        id: &str,
    ) -> Result<(), GatewayError> {
        // 2. Atomically claim the approval (first writer wins)
        let claim_key = StateKey::new(namespace, tenant, KeyKind::Approval, format!("{id}:claim"));
        let is_claimed = self
            .state
            .check_and_set(&claim_key, "rejected", Some(Duration::from_secs(86400)))
            .await?;
        if !is_claimed {
            return Err(GatewayError::ApprovalAlreadyDecided(
                "concurrent update".into(),
            ));
        }

        // Execute the rest, releasing the claim on failure
        let result = self.reject_approval_inner(namespace, tenant, id).await;
        if result.is_err() {
            let _ = self.state.delete(&claim_key).await;
        }
        result
    }

    /// Inner logic for `reject_approval`, called after the claim is acquired.
    async fn reject_approval_inner(
        &self,
        namespace: &str,
        tenant: &str,
        id: &str,
    ) -> Result<(), GatewayError> {
        // 3. Read the approval record
        let approval_key = StateKey::new(namespace, tenant, KeyKind::Approval, id);
        let raw = self
            .state
            .get(&approval_key)
            .await?
            .ok_or(GatewayError::ApprovalNotFound)?;
        let val = self.decrypt_state_value(&raw)?;
        let record: ApprovalRecord = serde_json::from_str(&val)
            .map_err(|e| GatewayError::Configuration(format!("corrupt approval record: {e}")))?;

        if record.status != "pending" {
            return Err(GatewayError::ApprovalAlreadyDecided(record.status));
        }
        if self.clock.now() >= record.expires_at {
            return Err(GatewayError::ApprovalNotFound);
        }

        // 4. Update status to "rejected"
        let mut updated = record.clone();
        updated.status = "rejected".to_string();
        updated.decided_at = Some(self.clock.now());
        let updated_json = serde_json::to_string(&updated).map_err(|e| {
            GatewayError::Configuration(format!("failed to serialize approval: {e}"))
        })?;
        let updated_encrypted = self.encrypt_state_value(&updated_json)?;
        self.state
            .set(&approval_key, &updated_encrypted, None)
            .await?;

        self.emit_stream_event(StreamEvent {
            id: uuid::Uuid::now_v7().to_string(),
            timestamp: self.clock.now(),
            event_type: StreamEventType::ApprovalResolved {
                approval_id: id.to_string(),
                decision: "rejected".to_string(),
            },
            namespace: namespace.to_string(),
            tenant: tenant.to_string(),
            action_type: Some(record.action.action_type.clone()),
            action_id: Some(record.action.id.to_string()),
        });

        Ok(())
    }

    /// Retry sending the notification for a pending approval.
    ///
    /// Re-reads the approval record, re-sends the notification via the provider
    /// specified in the original rule, and updates `notification_sent` on success.
    /// Returns `true` if the notification was successfully sent.
    #[allow(clippy::too_many_lines)]
    pub async fn retry_approval_notification(
        &self,
        namespace: &str,
        tenant: &str,
        id: &str,
    ) -> Result<bool, GatewayError> {
        // Read the approval record
        let approval_key = StateKey::new(namespace, tenant, KeyKind::Approval, id);
        let raw = self
            .state
            .get(&approval_key)
            .await?
            .ok_or(GatewayError::ApprovalNotFound)?;
        let val = self.decrypt_state_value(&raw)?;
        let record: ApprovalRecord = serde_json::from_str(&val)
            .map_err(|e| GatewayError::Configuration(format!("corrupt approval record: {e}")))?;

        if record.status != "pending" || record.notification_sent {
            return Ok(false);
        }

        // Check if expired
        if record.expires_at <= self.clock.now() {
            return Ok(false);
        }

        // Compute HMAC signature for the URLs (includes expires_at)
        let expires_ts = approval_signature_expiry(record.expires_at);
        let (sig, kid) = self.compute_approval_sig(namespace, tenant, id, expires_ts);

        let external_url = self
            .external_url
            .as_deref()
            .unwrap_or("http://localhost:8080");
        let approve_url = format!(
            "{external_url}/v1/approvals/{id}/approve?sig={sig}&expires_at={expires_ts}&kid={kid}"
        );
        let reject_url = format!(
            "{external_url}/v1/approvals/{id}/reject?sig={sig}&expires_at={expires_ts}&kid={kid}"
        );

        let notification_payload = serde_json::json!({
            "subject": format!("Approval Required: {}", record.action.action_type),
            "body": format!(
                "Action '{}' requires approval.\n\nReason: {}\n\nApprove: {}\nReject: {}",
                record.action.action_type,
                record.message.as_deref().unwrap_or("Approval required"),
                approve_url,
                reject_url,
            ),
            "approval_url": &approve_url,
            "reject_url": &reject_url,
            "action_id": record.action.id.to_string(),
            "action_type": &record.action.action_type,
            "namespace": namespace,
            "tenant": tenant,
            "expires_at": record.expires_at.to_rfc3339(),
        });

        // Look up the notification provider from the rule that created this approval.
        // We re-evaluate rules to find the matching RequestApproval rule.
        let mut eval_ctx = EvalContext::new(&record.action, self.state.as_ref(), &self.environment)
            .with_now(self.clock.now());
        if let Some(ref emb) = self.embedding {
            eval_ctx = eval_ctx.with_embedding(Arc::clone(emb));
        }
        if let Some(ref wasm) = self.wasm_runtime {
            eval_ctx = eval_ctx.with_wasm_runtime(Arc::clone(wasm));
        }
        if let Some(tz) = self.default_timezone {
            eval_ctx = eval_ctx.with_timezone(tz);
        }
        let engine = self.rule_snapshot();
        let verdict = engine.evaluate(&eval_ctx).await?;

        let notify_provider = if let RuleVerdict::RequestApproval {
            notify_provider, ..
        } = &verdict
        {
            notify_provider.clone()
        } else {
            // Rules changed; can't determine the provider
            warn!(
                approval_id = %id,
                "rules changed since approval was created, cannot determine notification provider"
            );
            return Ok(false);
        };

        let Some(provider) = self.providers.get(&notify_provider) else {
            error!(
                provider = %notify_provider,
                approval_id = %id,
                "notification provider not found during retry"
            );
            return Ok(false);
        };

        let notification = Action::new(
            namespace,
            tenant,
            notify_provider.as_str(),
            "approval_notification",
            notification_payload,
        );
        let result = self
            .invoke_provider(
                &notification,
                &provider,
                None,
                ProviderInvocationOrigin::ApprovalRetry,
                None,
                None,
            )
            .await;

        if let ActionOutcome::Failed(err) = &result {
            error!(
                error = %err.message,
                approval_id = %id,
                "approval notification retry failed"
            );
            return Ok(false);
        }

        // Update the record with notification_sent = true
        let mut updated = record;
        updated.notification_sent = true;
        let updated_json = serde_json::to_string(&updated).map_err(|e| {
            GatewayError::Configuration(format!("failed to serialize approval: {e}"))
        })?;
        let updated_encrypted = self.encrypt_state_value(&updated_json)?;

        // Preserve the original TTL by computing remaining time
        let remaining = updated.expires_at - self.clock.now();
        #[allow(clippy::cast_sign_loss)]
        let ttl = if remaining.num_seconds() > 0 {
            Some(Duration::from_secs(remaining.num_seconds() as u64))
        } else {
            None
        };
        self.state
            .set(&approval_key, &updated_encrypted, ttl)
            .await?;

        info!(approval_id = %id, "approval notification retry succeeded");
        Ok(true)
    }

    /// Get the status of an approval by namespace, tenant, ID, and HMAC signature.
    pub async fn get_approval_status(
        &self,
        namespace: &str,
        tenant: &str,
        id: &str,
        sig: &str,
        expires_at: i64,
        kid: Option<&str>,
    ) -> Result<Option<ApprovalStatus>, GatewayError> {
        // Verify HMAC signature
        if !self.verify_approval_sig(namespace, tenant, id, expires_at, sig, kid) {
            return Ok(None);
        }

        let approval_key = StateKey::new(namespace, tenant, KeyKind::Approval, id);
        let Some(raw) = self.state.get(&approval_key).await? else {
            return Ok(None);
        };

        let val = self.decrypt_state_value(&raw)?;
        let record: ApprovalRecord = serde_json::from_str(&val)
            .map_err(|e| GatewayError::Configuration(format!("corrupt approval record: {e}")))?;

        Ok(Some(ApprovalStatus {
            token: record.token,
            status: record.status,
            rule: record.rule,
            created_at: record.created_at,
            expires_at: record.expires_at,
            decided_at: record.decided_at,
            message: record.message,
        }))
    }

    /// List one bounded page of pending approvals for a namespace/tenant.
    pub async fn list_pending_approvals_page(
        &self,
        namespace: &str,
        tenant: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<GatewayListPage<ApprovalStatus>, GatewayError> {
        let bounded_limit = limit.clamp(1, 100);
        let deadline = Duration::from_secs(2);
        let page = tokio::time::timeout(
            deadline,
            self.state.scan_keys_page_bounded(
                namespace,
                tenant,
                KeyKind::Approval,
                None,
                after,
                bounded_limit,
            ),
        )
        .await
        .map_err(|_| GatewayError::State(acteon_state::StateError::Timeout(deadline)))??;

        let mut results = Vec::new();
        for (_key, raw) in page.entries {
            let Ok(val) = self.decrypt_state_value(&raw) else {
                continue;
            };
            if let Ok(record) = serde_json::from_str::<ApprovalRecord>(&val) {
                results.push(ApprovalStatus {
                    token: record.token,
                    status: record.status,
                    rule: record.rule,
                    created_at: record.created_at,
                    expires_at: record.expires_at,
                    decided_at: record.decided_at,
                    message: record.message,
                });
            }
        }
        Ok(GatewayListPage {
            entries: results,
            next_cursor: page.next_cursor,
            examined: page.examined,
            index_migration: page.index_migration,
        })
    }

    /// List pending approvals for a namespace/tenant.
    ///
    /// Traverses bounded candidate pages (up to 10 pages / 1,000 candidates).
    /// Callers requiring explicit continuation should use [`Self::list_pending_approvals_page`].
    pub async fn list_pending_approvals(
        &self,
        namespace: &str,
        tenant: &str,
    ) -> Result<Vec<ApprovalStatus>, GatewayError> {
        let mut results = Vec::new();
        let mut cursor: Option<String> = None;
        let mut data_pages = 0usize;
        let mut migration_hops = 0usize;
        while data_pages < 10 && migration_hops < 256 {
            let page = self
                .list_pending_approvals_page(namespace, tenant, cursor.as_deref(), 100)
                .await?;
            if page.entries.is_empty() && page.index_migration {
                migration_hops += 1;
            } else {
                data_pages += 1;
                results.extend(page.entries);
            }
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        Ok(results)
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

/// A read-only wrapper for a [`StateStore`] that allows overriding specific keys.
/// Used by the Rule Playground to simulate different state conditions.
struct PlaygroundStateStore<'a> {
    inner: &'a dyn acteon_state::StateStore,
    overrides: HashMap<String, String>,
}

#[async_trait::async_trait]
impl acteon_state::StateStore for PlaygroundStateStore<'_> {
    async fn compare_and_delete(
        &self,
        _: &acteon_state::StateKey,
        _: u64,
    ) -> Result<bool, acteon_state::StateError> {
        Err(acteon_state::StateError::Backend(
            "Playground state store is read-only".into(),
        ))
    }
    async fn get(
        &self,
        key: &acteon_state::StateKey,
    ) -> Result<Option<String>, acteon_state::StateError> {
        // Try the overrides map first.  We check for both the full canonical key
        // and just the ID part for convenience.
        if let Some(val) = self.overrides.get(&key.canonical()) {
            return Ok(Some(val.clone()));
        }
        if let Some(val) = self.overrides.get(&key.id) {
            return Ok(Some(val.clone()));
        }
        self.inner.get(key).await
    }

    async fn get_versioned(
        &self,
        key: &acteon_state::StateKey,
    ) -> Result<Option<(String, u64)>, acteon_state::StateError> {
        // Overrides expose the value but no version metadata; callers
        // that go through the playground are expected to read-only,
        // so version 0 ("never seen a version") is the safe answer.
        if let Some(val) = self.overrides.get(&key.canonical()) {
            return Ok(Some((val.clone(), 0)));
        }
        if let Some(val) = self.overrides.get(&key.id) {
            return Ok(Some((val.clone(), 0)));
        }
        self.inner.get_versioned(key).await
    }

    // All other methods are no-ops or errors since the playground is read-only.
    async fn set(
        &self,
        _: &acteon_state::StateKey,
        _: &str,
        _: Option<Duration>,
    ) -> Result<(), acteon_state::StateError> {
        Err(acteon_state::StateError::Backend(
            "Playground state store is read-only".into(),
        ))
    }
    async fn check_and_set(
        &self,
        _: &acteon_state::StateKey,
        _: &str,
        _: Option<Duration>,
    ) -> Result<bool, acteon_state::StateError> {
        Err(acteon_state::StateError::Backend(
            "Playground state store is read-only".into(),
        ))
    }
    async fn delete(&self, _: &acteon_state::StateKey) -> Result<bool, acteon_state::StateError> {
        Err(acteon_state::StateError::Backend(
            "Playground state store is read-only".into(),
        ))
    }
    async fn increment(
        &self,
        _: &acteon_state::StateKey,
        _: i64,
        _: Option<Duration>,
    ) -> Result<i64, acteon_state::StateError> {
        Err(acteon_state::StateError::Backend(
            "Playground state store is read-only".into(),
        ))
    }
    async fn compare_and_swap(
        &self,
        _: &acteon_state::StateKey,
        _: u64,
        _: &str,
        _: Option<Duration>,
    ) -> Result<acteon_state::CasResult, acteon_state::StateError> {
        Err(acteon_state::StateError::Backend(
            "Playground state store is read-only".into(),
        ))
    }
    async fn scan_keys(
        &self,
        ns: &str,
        t: &str,
        k: acteon_state::KeyKind,
        p: Option<&str>,
    ) -> Result<Vec<(String, String)>, acteon_state::StateError> {
        self.inner.scan_keys(ns, t, k, p).await
    }
    async fn scan_keys_by_kind(
        &self,
        k: acteon_state::KeyKind,
    ) -> Result<Vec<(String, String)>, acteon_state::StateError> {
        self.inner.scan_keys_by_kind(k).await
    }
    async fn scan_keys_page_bounded(
        &self,
        ns: &str,
        t: &str,
        k: acteon_state::KeyKind,
        p: Option<&str>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<acteon_state::BoundedStateScanPage, acteon_state::StateError> {
        self.inner
            .scan_keys_page_bounded(ns, t, k, p, after, limit)
            .await
    }
    async fn scan_keys_by_kind_page_bounded(
        &self,
        k: acteon_state::KeyKind,
        after: Option<&str>,
        limit: usize,
    ) -> Result<acteon_state::BoundedStateScanPage, acteon_state::StateError> {
        self.inner
            .scan_keys_by_kind_page_bounded(k, after, limit)
            .await
    }
    async fn scan_keys_page(
        &self,
        ns: &str,
        t: &str,
        k: acteon_state::KeyKind,
        p: Option<&str>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<acteon_state::StateScanPage, acteon_state::StateError> {
        self.inner.scan_keys_page(ns, t, k, p, after, limit).await
    }
    async fn scan_keys_by_kind_page(
        &self,
        k: acteon_state::KeyKind,
        after: Option<&str>,
        limit: usize,
    ) -> Result<acteon_state::StateScanPage, acteon_state::StateError> {
        self.inner.scan_keys_by_kind_page(k, after, limit).await
    }
    async fn scan_hint_keys_page(
        &self,
        ns: &str,
        t: &str,
        k: acteon_state::KeyKind,
        after: Option<&str>,
        limit: usize,
    ) -> Result<acteon_state::BoundedStateScanPage, acteon_state::StateError> {
        self.inner.scan_hint_keys_page(ns, t, k, after, limit).await
    }
    async fn index_timeout(
        &self,
        _: &acteon_state::StateKey,
        _: i64,
    ) -> Result<(), acteon_state::StateError> {
        Err(acteon_state::StateError::Backend(
            "Playground state store is read-only".into(),
        ))
    }
    async fn remove_timeout_index(
        &self,
        _: &acteon_state::StateKey,
    ) -> Result<(), acteon_state::StateError> {
        Err(acteon_state::StateError::Backend(
            "Playground state store is read-only".into(),
        ))
    }
    async fn get_expired_timeouts(
        &self,
        now: i64,
    ) -> Result<Vec<String>, acteon_state::StateError> {
        self.inner.get_expired_timeouts(now).await
    }
    async fn index_chain_ready(
        &self,
        _: &acteon_state::StateKey,
        _: i64,
    ) -> Result<(), acteon_state::StateError> {
        Err(acteon_state::StateError::Backend(
            "Playground state store is read-only".into(),
        ))
    }
    async fn remove_chain_ready_index(
        &self,
        _: &acteon_state::StateKey,
    ) -> Result<(), acteon_state::StateError> {
        Err(acteon_state::StateError::Backend(
            "Playground state store is read-only".into(),
        ))
    }
    async fn get_ready_chains(&self, now: i64) -> Result<Vec<String>, acteon_state::StateError> {
        self.inner.get_ready_chains(now).await
    }
}

/// Helper to wrap a reference to a [`StateStore`] as a trait object.
struct BorrowedStateStore<'a>(&'a dyn acteon_state::StateStore);

#[async_trait::async_trait]
impl acteon_state::StateStore for BorrowedStateStore<'_> {
    async fn scan_due_page_bounded(
        &self,
        index: acteon_state::DueIndex,
        now_ms: i64,
        after: Option<&str>,
        limit: usize,
    ) -> Result<acteon_state::BoundedStateScanPage, acteon_state::StateError> {
        self.0
            .scan_due_page_bounded(index, now_ms, after, limit)
            .await
    }

    async fn compare_and_delete_value(
        &self,
        key: &acteon_state::StateKey,
        version: u64,
        value: &str,
    ) -> Result<bool, acteon_state::StateError> {
        self.0.compare_and_delete_value(key, version, value).await
    }

    async fn compare_and_delete(
        &self,
        key: &acteon_state::StateKey,
        version: u64,
    ) -> Result<bool, acteon_state::StateError> {
        self.0.compare_and_delete(key, version).await
    }
    async fn get(
        &self,
        k: &acteon_state::StateKey,
    ) -> Result<Option<String>, acteon_state::StateError> {
        self.0.get(k).await
    }
    async fn get_versioned(
        &self,
        k: &acteon_state::StateKey,
    ) -> Result<Option<(String, u64)>, acteon_state::StateError> {
        self.0.get_versioned(k).await
    }
    async fn set(
        &self,
        k: &acteon_state::StateKey,
        v: &str,
        d: Option<Duration>,
    ) -> Result<(), acteon_state::StateError> {
        self.0.set(k, v, d).await
    }
    async fn check_and_set(
        &self,
        k: &acteon_state::StateKey,
        v: &str,
        d: Option<Duration>,
    ) -> Result<bool, acteon_state::StateError> {
        self.0.check_and_set(k, v, d).await
    }
    async fn delete(&self, k: &acteon_state::StateKey) -> Result<bool, acteon_state::StateError> {
        self.0.delete(k).await
    }
    async fn increment(
        &self,
        k: &acteon_state::StateKey,
        d: i64,
        t: Option<Duration>,
    ) -> Result<i64, acteon_state::StateError> {
        self.0.increment(k, d, t).await
    }
    async fn compare_and_swap(
        &self,
        k: &acteon_state::StateKey,
        ev: u64,
        nv: &str,
        t: Option<Duration>,
    ) -> Result<acteon_state::CasResult, acteon_state::StateError> {
        self.0.compare_and_swap(k, ev, nv, t).await
    }
    async fn scan_keys(
        &self,
        ns: &str,
        t: &str,
        k: acteon_state::KeyKind,
        p: Option<&str>,
    ) -> Result<Vec<(String, String)>, acteon_state::StateError> {
        self.0.scan_keys(ns, t, k, p).await
    }
    async fn scan_keys_by_kind(
        &self,
        k: acteon_state::KeyKind,
    ) -> Result<Vec<(String, String)>, acteon_state::StateError> {
        self.0.scan_keys_by_kind(k).await
    }
    async fn scan_keys_page_bounded(
        &self,
        ns: &str,
        t: &str,
        k: acteon_state::KeyKind,
        p: Option<&str>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<acteon_state::BoundedStateScanPage, acteon_state::StateError> {
        self.0
            .scan_keys_page_bounded(ns, t, k, p, after, limit)
            .await
    }
    async fn scan_keys_by_kind_page_bounded(
        &self,
        k: acteon_state::KeyKind,
        after: Option<&str>,
        limit: usize,
    ) -> Result<acteon_state::BoundedStateScanPage, acteon_state::StateError> {
        self.0.scan_keys_by_kind_page_bounded(k, after, limit).await
    }
    async fn scan_keys_page(
        &self,
        ns: &str,
        t: &str,
        k: acteon_state::KeyKind,
        p: Option<&str>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<acteon_state::StateScanPage, acteon_state::StateError> {
        self.0.scan_keys_page(ns, t, k, p, after, limit).await
    }
    async fn scan_keys_by_kind_page(
        &self,
        k: acteon_state::KeyKind,
        after: Option<&str>,
        limit: usize,
    ) -> Result<acteon_state::StateScanPage, acteon_state::StateError> {
        self.0.scan_keys_by_kind_page(k, after, limit).await
    }
    async fn scan_hint_keys_page(
        &self,
        ns: &str,
        t: &str,
        k: acteon_state::KeyKind,
        after: Option<&str>,
        limit: usize,
    ) -> Result<acteon_state::BoundedStateScanPage, acteon_state::StateError> {
        self.0.scan_hint_keys_page(ns, t, k, after, limit).await
    }
    async fn index_timeout(
        &self,
        k: &acteon_state::StateKey,
        e: i64,
    ) -> Result<(), acteon_state::StateError> {
        self.0.index_timeout(k, e).await
    }
    async fn remove_timeout_index(
        &self,
        k: &acteon_state::StateKey,
    ) -> Result<(), acteon_state::StateError> {
        self.0.remove_timeout_index(k).await
    }
    async fn get_expired_timeouts(&self, n: i64) -> Result<Vec<String>, acteon_state::StateError> {
        self.0.get_expired_timeouts(n).await
    }
    async fn index_chain_ready(
        &self,
        k: &acteon_state::StateKey,
        r: i64,
    ) -> Result<(), acteon_state::StateError> {
        self.0.index_chain_ready(k, r).await
    }
    async fn remove_chain_ready_index(
        &self,
        k: &acteon_state::StateKey,
    ) -> Result<(), acteon_state::StateError> {
        self.0.remove_chain_ready_index(k).await
    }
    async fn get_ready_chains(&self, n: i64) -> Result<Vec<String>, acteon_state::StateError> {
        self.0.get_ready_chains(n).await
    }
}

// -- Audit helpers (moved to audit_helpers.rs) -------------------------------

use crate::audit_helpers::{
    build_audit_record, build_intent_audit_record, enrich_audit_metadata, is_adjacent_in_path,
    matched_rule_name,
};

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::time::Duration;

    use async_trait::async_trait;

    use acteon_core::{Action, ActionOutcome, ProviderResponse};
    use acteon_executor::ExecutorConfig;
    use acteon_provider::{DynProvider, ProviderError};
    use acteon_rules::ir::expr::Expr;
    use acteon_rules::ir::rule::{Rule, RuleAction};
    use acteon_state_memory::{MemoryDistributedLock, MemoryStateStore};

    use crate::builder::GatewayBuilder;

    // -- Mock provider --------------------------------------------------------

    struct MockProvider {
        provider_name: String,
    }

    impl MockProvider {
        fn new(name: &str) -> Self {
            Self {
                provider_name: name.to_owned(),
            }
        }
    }

    #[async_trait]
    impl DynProvider for MockProvider {
        fn name(&self) -> &str {
            &self.provider_name
        }

        async fn execute(&self, _action: &Action) -> Result<ProviderResponse, ProviderError> {
            Ok(ProviderResponse::success(serde_json::json!({"ok": true})))
        }

        async fn health_check(&self) -> Result<(), ProviderError> {
            Ok(())
        }
    }

    // -- Helpers --------------------------------------------------------------

    fn test_action() -> Action {
        Action::new(
            "notifications",
            "tenant-1",
            "email",
            "send_email",
            serde_json::json!({"to": "user@example.com"}),
        )
    }

    fn build_gateway(rules: Vec<Rule>) -> crate::gateway::Gateway {
        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());

        GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .rules(rules)
            .provider(Arc::new(MockProvider::new("email")))
            .provider(Arc::new(MockProvider::new("sms-fallback")))
            .executor_config(ExecutorConfig {
                max_retries: 0,
                execution_timeout: Duration::from_secs(5),
                max_concurrent: 10,
                ..ExecutorConfig::default()
            })
            .build()
            .expect("gateway should build")
    }

    // -- Capturing provider ---------------------------------------------------

    struct CapturingProvider {
        provider_name: String,
        captured: Arc<Mutex<Vec<serde_json::Value>>>,
    }

    impl CapturingProvider {
        fn new(name: &str) -> (Self, Arc<Mutex<Vec<serde_json::Value>>>) {
            let captured = Arc::new(Mutex::new(Vec::new()));
            (
                Self {
                    provider_name: name.to_owned(),
                    captured: Arc::clone(&captured),
                },
                captured,
            )
        }
    }

    #[async_trait]
    impl DynProvider for CapturingProvider {
        fn name(&self) -> &str {
            &self.provider_name
        }

        async fn execute(&self, action: &Action) -> Result<ProviderResponse, ProviderError> {
            self.captured.lock().unwrap().push(action.payload.clone());
            Ok(ProviderResponse::success(serde_json::json!({"ok": true})))
        }

        async fn health_check(&self) -> Result<(), ProviderError> {
            Ok(())
        }
    }

    fn build_capturing_gateway(
        rules: Vec<Rule>,
    ) -> (crate::gateway::Gateway, Arc<Mutex<Vec<serde_json::Value>>>) {
        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());
        let (provider, captured) = CapturingProvider::new("email");

        let gw = GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .rules(rules)
            .provider(Arc::new(provider))
            .executor_config(ExecutorConfig {
                max_retries: 0,
                execution_timeout: Duration::from_secs(5),
                max_concurrent: 10,
                ..ExecutorConfig::default()
            })
            .build()
            .expect("gateway should build");
        (gw, captured)
    }

    // -- Tests ----------------------------------------------------------------

    #[tokio::test]
    async fn dispatch_lock_guard_releases_lock_on_drop() {
        // An early-return / error path in dispatch_inner drops the
        // DispatchLockGuard without an explicit take()+release. The Drop must
        // still free the lock, so a retry that reuses the same action.id is not
        // blocked until the 30s TTL lapses.
        use acteon_state::DistributedLock;
        let lock: Arc<dyn DistributedLock> = Arc::new(MemoryDistributedLock::new());
        let g = lock
            .acquire("leak-test", Duration::from_secs(30), Duration::from_secs(5))
            .await
            .expect("first acquire should succeed");
        {
            let _wrapper = super::DispatchLockGuard(Some(g));
            // dropped here without take() — simulates a `?` early return
        }
        // The release is spawned onto the runtime; yield so it runs.
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        let again = lock
            .acquire("leak-test", Duration::from_secs(30), Duration::from_secs(2))
            .await;
        assert!(
            again.is_ok(),
            "lock must be re-acquirable after the guard wrapper is dropped"
        );
    }

    #[tokio::test]
    async fn dispatch_allow_no_rules() {
        let gw = build_gateway(vec![]);
        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(
            matches!(outcome, ActionOutcome::Executed(_)),
            "no rules should default to Allow and execute"
        );

        let snap = gw.metrics().snapshot();
        assert_eq!(snap.dispatched, 1);
        assert_eq!(snap.executed, 1);
    }

    #[tokio::test]
    async fn dispatch_dedup_second_is_deduplicated() {
        let rules = vec![Rule::new(
            "dedup",
            Expr::Bool(true),
            RuleAction::Deduplicate {
                ttl_seconds: Some(300),
            },
        )];
        let gw = build_gateway(rules);

        let mut action = test_action();
        action.dedup_key = Some("unique-key".into());

        // First dispatch should execute.
        let outcome1 = gw.dispatch(action.clone(), None).await.unwrap();
        assert!(matches!(outcome1, ActionOutcome::Executed(_)));

        // Second dispatch with same dedup key should be deduplicated.
        let outcome2 = gw.dispatch(action, None).await.unwrap();
        assert!(matches!(outcome2, ActionOutcome::Deduplicated));

        let snap = gw.metrics().snapshot();
        assert_eq!(snap.dispatched, 2);
        assert_eq!(snap.executed, 1);
        assert_eq!(snap.deduplicated, 1);
    }

    #[tokio::test]
    async fn dispatch_suppress() {
        let rules = vec![Rule::new(
            "block-all",
            Expr::Bool(true),
            RuleAction::Suppress,
        )];
        let gw = build_gateway(rules);

        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(matches!(outcome, ActionOutcome::Suppressed { .. }));

        let snap = gw.metrics().snapshot();
        assert_eq!(snap.suppressed, 1);
    }

    #[tokio::test]
    async fn dispatch_deny_maps_to_suppressed() {
        let rules = vec![Rule::new("deny-all", Expr::Bool(true), RuleAction::Deny)];
        let gw = build_gateway(rules);

        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        match outcome {
            ActionOutcome::Suppressed { rule } => {
                assert_eq!(rule, "deny-all");
            }
            other => panic!("expected Suppressed, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn dispatch_reroute() {
        let rules = vec![Rule::new(
            "reroute-sms",
            Expr::Bool(true),
            RuleAction::Reroute {
                target_provider: "sms-fallback".into(),
            },
        )];
        let gw = build_gateway(rules);

        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        match outcome {
            ActionOutcome::Rerouted {
                original_provider,
                new_provider,
                ..
            } => {
                assert_eq!(original_provider, "email");
                assert_eq!(new_provider, "sms-fallback");
            }
            other => panic!("expected Rerouted, got {other:?}"),
        }

        let snap = gw.metrics().snapshot();
        assert_eq!(snap.rerouted, 1);
    }

    #[tokio::test]
    async fn dispatch_throttle() {
        let max = 5;
        let rules = vec![Rule::new(
            "rate-limit",
            Expr::Bool(true),
            RuleAction::Throttle {
                max_count: max,
                window_seconds: 60,
            },
        )];
        let gw = build_gateway(rules);

        // First `max` dispatches should execute.
        for i in 0..max {
            let outcome = gw.dispatch(test_action(), None).await.unwrap();
            assert!(
                matches!(outcome, ActionOutcome::Executed(_)),
                "dispatch {i} should execute, got {outcome:?}"
            );
        }

        // Next dispatch should be throttled.
        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        match outcome {
            ActionOutcome::Throttled { retry_after } => {
                assert_eq!(retry_after, Duration::from_secs(60));
            }
            other => panic!("expected Throttled, got {other:?}"),
        }

        let snap = gw.metrics().snapshot();
        assert_eq!(snap.executed, max);
        assert_eq!(snap.throttled, 1);
    }

    #[tokio::test]
    async fn throttle_allows_up_to_max_count() {
        let max = 3;
        let rules = vec![Rule::new(
            "exact-limit",
            Expr::Bool(true),
            RuleAction::Throttle {
                max_count: max,
                window_seconds: 120,
            },
        )];
        let gw = build_gateway(rules);

        for _ in 0..max {
            let outcome = gw.dispatch(test_action(), None).await.unwrap();
            assert!(matches!(outcome, ActionOutcome::Executed(_)));
        }

        let snap = gw.metrics().snapshot();
        assert_eq!(snap.executed, max);
        assert_eq!(snap.throttled, 0);
    }

    #[tokio::test]
    async fn throttle_different_rules_have_separate_counters() {
        let rules_a = vec![Rule::new(
            "limit-a",
            Expr::Bool(true),
            RuleAction::Throttle {
                max_count: 1,
                window_seconds: 60,
            },
        )];
        let rules_b = vec![Rule::new(
            "limit-b",
            Expr::Bool(true),
            RuleAction::Throttle {
                max_count: 1,
                window_seconds: 60,
            },
        )];

        // Two gateways sharing the same state store but with different rule names.
        let state: Arc<dyn acteon_state::StateStore> = Arc::new(MemoryStateStore::new());
        let lock: Arc<dyn acteon_state::DistributedLock> = Arc::new(MemoryDistributedLock::new());

        let gw_a = GatewayBuilder::new()
            .state(Arc::clone(&state))
            .lock(Arc::clone(&lock))
            .provider(Arc::new(MockProvider::new("email")))
            .rules(rules_a)
            .executor_config(ExecutorConfig {
                max_retries: 0,
                execution_timeout: Duration::from_secs(5),
                max_concurrent: 10,
                ..ExecutorConfig::default()
            })
            .build()
            .expect("gateway a should build");
        let gw_b = GatewayBuilder::new()
            .state(Arc::clone(&state))
            .lock(Arc::clone(&lock))
            .provider(Arc::new(MockProvider::new("email")))
            .rules(rules_b)
            .executor_config(ExecutorConfig {
                max_retries: 0,
                execution_timeout: Duration::from_secs(5),
                max_concurrent: 10,
                ..ExecutorConfig::default()
            })
            .build()
            .expect("gateway b should build");

        // Both should allow their first dispatch.
        let out_a = gw_a.dispatch(test_action(), None).await.unwrap();
        assert!(matches!(out_a, ActionOutcome::Executed(_)));

        let out_b = gw_b.dispatch(test_action(), None).await.unwrap();
        assert!(matches!(out_b, ActionOutcome::Executed(_)));

        // Both should throttle the second.
        let out_a2 = gw_a.dispatch(test_action(), None).await.unwrap();
        assert!(matches!(out_a2, ActionOutcome::Throttled { .. }));

        let out_b2 = gw_b.dispatch(test_action(), None).await.unwrap();
        assert!(matches!(out_b2, ActionOutcome::Throttled { .. }));
    }

    #[tokio::test]
    async fn dispatch_provider_not_found() {
        let gw = build_gateway(vec![]);

        // Action targeting a provider that is not registered.
        let mut action = test_action();
        action.provider = "nonexistent".into();

        let outcome = gw.dispatch(action, None).await.unwrap();
        assert!(
            matches!(outcome, ActionOutcome::Failed(_)),
            "missing provider should produce Failed outcome"
        );

        let snap = gw.metrics().snapshot();
        assert_eq!(snap.failed, 1);
    }

    #[tokio::test]
    async fn dispatch_reroute_provider_not_found() {
        let rules = vec![Rule::new(
            "reroute-missing",
            Expr::Bool(true),
            RuleAction::Reroute {
                target_provider: "does-not-exist".into(),
            },
        )];
        let gw = build_gateway(rules);

        let result = gw.dispatch(test_action(), None).await;
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            err.to_string().contains("does-not-exist"),
            "error should mention the missing provider"
        );
    }

    #[tokio::test]
    async fn dispatch_modify_stub_executes() {
        let rules = vec![Rule::new(
            "modify-stub",
            Expr::Bool(true),
            RuleAction::Modify {
                changes: serde_json::json!({"priority": "high"}),
            },
        )];
        let (gw, captured) = build_capturing_gateway(rules);

        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(
            matches!(outcome, ActionOutcome::Executed(_)),
            "modify should execute the action"
        );

        let payloads = captured.lock().unwrap();
        assert_eq!(payloads.len(), 1);
        assert_eq!(payloads[0]["priority"], "high");
        assert_eq!(payloads[0]["to"], "user@example.com");
    }

    #[tokio::test]
    async fn dispatch_modify_changes_payload() {
        let rules = vec![Rule::new(
            "modify-payload",
            Expr::Bool(true),
            RuleAction::Modify {
                changes: serde_json::json!({"priority": "high", "to": "admin@example.com"}),
            },
        )];
        let (gw, captured) = build_capturing_gateway(rules);

        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(
            matches!(outcome, ActionOutcome::Executed(_)),
            "modify should execute the action"
        );

        let payloads = captured.lock().unwrap();
        assert_eq!(payloads.len(), 1);
        // The original payload had {"to": "user@example.com"}.
        // The merge patch overwrites "to" and adds "priority".
        assert_eq!(payloads[0]["to"], "admin@example.com");
        assert_eq!(payloads[0]["priority"], "high");
    }

    #[tokio::test]
    async fn dispatch_batch_collects_results() {
        let gw = build_gateway(vec![]);

        let actions = vec![test_action(), test_action(), test_action()];
        let results = gw.dispatch_batch(actions, None).await;

        assert_eq!(results.len(), 3);
        for result in &results {
            assert!(result.is_ok());
        }

        let snap = gw.metrics().snapshot();
        assert_eq!(snap.dispatched, 3);
        assert_eq!(snap.executed, 3);
    }

    /// Regression test for the `buffer_unordered` → `buffered` fix in
    /// `dispatch_batch_inner`. Submits a batch where earlier actions
    /// take longer to execute than later ones, then asserts every
    /// result slot echoes the tag of the action at the same input
    /// index. If the stream were still unordered, index 0 (the
    /// slowest) would end up last in completion order and land in
    /// the wrong slot.
    #[tokio::test]
    async fn dispatch_batch_preserves_order_under_latency_skew() {
        use tokio::time::sleep;

        struct LatencySkewProvider;

        #[async_trait]
        impl DynProvider for LatencySkewProvider {
            fn name(&self) -> &str {
                "email"
            }
            async fn execute(&self, action: &Action) -> Result<ProviderResponse, ProviderError> {
                let delay_ms = action
                    .payload
                    .get("delay_ms")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0);
                let tag = action
                    .payload
                    .get("tag")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                sleep(Duration::from_millis(delay_ms)).await;
                Ok(ProviderResponse::success(serde_json::json!({ "tag": tag })))
            }
            async fn health_check(&self) -> Result<(), ProviderError> {
                Ok(())
            }
        }

        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());
        let gw = GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .provider(Arc::new(LatencySkewProvider))
            .executor_config(ExecutorConfig {
                max_retries: 0,
                execution_timeout: Duration::from_secs(5),
                max_concurrent: 10,
                ..ExecutorConfig::default()
            })
            .build()
            .expect("gateway should build");

        // Delays decrease with index: idx 0 waits 200ms, idx 4 waits 0ms.
        // In completion order the results would be 4, 3, 2, 1, 0.
        // Since BATCH_CONCURRENCY=32 is above our batch size of 5,
        // every action runs concurrently — the skew is the whole
        // point.
        let actions: Vec<Action> = (0..5usize)
            .map(|i| {
                let delay = (4 - i) * 50;
                Action::new(
                    "notifications",
                    "tenant-1",
                    "email",
                    "send_email",
                    serde_json::json!({
                        "tag": format!("idx-{i}"),
                        "delay_ms": delay,
                    }),
                )
            })
            .collect();

        let results = gw.dispatch_batch(actions, None).await;
        assert_eq!(results.len(), 5);
        for (expected_idx, result) in results.iter().enumerate() {
            let outcome = result.as_ref().expect("action should execute");
            let ActionOutcome::Executed(resp) = outcome else {
                panic!("expected Executed, got {outcome:?}");
            };
            let actual_tag = resp.body.get("tag").and_then(serde_json::Value::as_str);
            assert_eq!(
                actual_tag,
                Some(format!("idx-{expected_idx}").as_str()),
                "result at index {expected_idx} carries the wrong tag — \
                 batch ordering has regressed"
            );
        }
    }

    #[tokio::test]
    async fn reload_rules_takes_effect() {
        let gw = build_gateway(vec![]);

        // Initially no rules -- action is executed.
        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(matches!(outcome, ActionOutcome::Executed(_)));

        // Reload with a suppress rule.
        gw.reload_rules(vec![Rule::new(
            "block",
            Expr::Bool(true),
            RuleAction::Suppress,
        )]);

        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(matches!(outcome, ActionOutcome::Suppressed { .. }));
    }

    #[tokio::test]
    async fn metrics_increment_correctly() {
        let gw = build_gateway(vec![]);

        // Dispatch several actions.
        for _ in 0..5 {
            let _ = gw.dispatch(test_action(), None).await;
        }

        let snap = gw.metrics().snapshot();
        assert_eq!(snap.dispatched, 5);
        assert_eq!(snap.executed, 5);
        assert_eq!(snap.deduplicated, 0);
        assert_eq!(snap.suppressed, 0);
        assert_eq!(snap.rerouted, 0);
        assert_eq!(snap.throttled, 0);
        assert_eq!(snap.failed, 0);
    }

    // -- Approval test helpers ------------------------------------------------

    use acteon_rules::ir::expr::BinaryOp;
    use acteon_state::{DistributedLock, StateStore};

    struct FailingMockProvider {
        provider_name: String,
    }

    impl FailingMockProvider {
        fn new(name: &str) -> Self {
            Self {
                provider_name: name.to_owned(),
            }
        }
    }

    #[async_trait]
    impl DynProvider for FailingMockProvider {
        fn name(&self) -> &str {
            &self.provider_name
        }

        async fn execute(&self, _action: &Action) -> Result<ProviderResponse, ProviderError> {
            // Use Connection (retryable) so circuit breaker counts this as
            // a provider health issue.
            Err(ProviderError::Connection("provider down".into()))
        }

        async fn health_check(&self) -> Result<(), ProviderError> {
            Ok(())
        }
    }

    /// Build a condition expression matching `action.action_type == "process_refund"`.
    fn refund_condition() -> Expr {
        Expr::Binary(
            BinaryOp::Eq,
            Box::new(Expr::Field(
                Box::new(Expr::Ident("action".into())),
                "action_type".into(),
            )),
            Box::new(Expr::String("process_refund".into())),
        )
    }

    fn approval_rule(timeout_seconds: u64) -> Rule {
        Rule::new(
            "approve-refunds",
            refund_condition(),
            RuleAction::RequestApproval {
                notify_provider: "slack".into(),
                timeout_seconds,
                message: Some("Requires approval".into()),
            },
        )
    }

    fn build_approval_gateway(
        rules: Vec<Rule>,
        providers: Vec<Arc<dyn DynProvider>>,
    ) -> crate::gateway::Gateway {
        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());
        build_approval_gateway_with_state(rules, providers, store, lock)
    }

    fn build_approval_gateway_with_state(
        rules: Vec<Rule>,
        providers: Vec<Arc<dyn DynProvider>>,
        store: Arc<dyn StateStore>,
        lock: Arc<dyn DistributedLock>,
    ) -> crate::gateway::Gateway {
        let mut builder = GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .rules(rules)
            .approval_secret(b"test-secret-key-for-approvals!!")
            .external_url("https://test.example.com");
        for p in providers {
            builder = builder.provider(p);
        }
        builder.build().expect("gateway should build")
    }

    fn refund_action() -> Action {
        Action::new(
            "payments",
            "tenant-1",
            "payments",
            "process_refund",
            serde_json::json!({"order_id": "ORD-123", "amount": 99.99}),
        )
    }

    fn parse_query_param(url: &str, param: &str) -> Option<String> {
        let query = url.split('?').nth(1)?;
        for pair in query.split('&') {
            let mut kv = pair.splitn(2, '=');
            if kv.next()? == param {
                return kv.next().map(String::from);
            }
        }
        None
    }

    // -- Approval tests -------------------------------------------------------

    #[tokio::test]
    async fn approval_dispatch_returns_pending_with_signed_urls() {
        let gw = build_approval_gateway(
            vec![approval_rule(3600)],
            vec![
                Arc::new(MockProvider::new("payments")),
                Arc::new(MockProvider::new("slack")),
            ],
        );

        let outcome = gw.dispatch(refund_action(), None).await.unwrap();
        match outcome {
            ActionOutcome::PendingApproval {
                approval_id,
                approve_url,
                reject_url,
                notification_sent,
                ..
            } => {
                assert!(!approval_id.is_empty(), "approval_id must be non-empty");
                assert!(
                    approve_url.starts_with("https://test.example.com/v1/approvals/"),
                    "approve_url should start with external_url prefix"
                );
                assert!(
                    reject_url.starts_with("https://test.example.com/v1/approvals/"),
                    "reject_url should start with external_url prefix"
                );
                assert!(
                    parse_query_param(&approve_url, "sig").is_some(),
                    "approve_url must contain sig param"
                );
                assert!(
                    parse_query_param(&approve_url, "expires_at").is_some(),
                    "approve_url must contain expires_at param"
                );
                assert!(
                    parse_query_param(&reject_url, "sig").is_some(),
                    "reject_url must contain sig param"
                );
                assert!(
                    parse_query_param(&reject_url, "expires_at").is_some(),
                    "reject_url must contain expires_at param"
                );
                assert!(
                    parse_query_param(&approve_url, "kid").is_some(),
                    "approve_url must contain kid param"
                );
                assert!(
                    parse_query_param(&reject_url, "kid").is_some(),
                    "reject_url must contain kid param"
                );
                assert!(
                    notification_sent,
                    "notification should be sent successfully"
                );
            }
            other => panic!("expected PendingApproval, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn approval_approve_executes_action() {
        let gw = build_approval_gateway(
            vec![approval_rule(3600)],
            vec![
                Arc::new(MockProvider::new("payments")),
                Arc::new(MockProvider::new("slack")),
            ],
        );

        let outcome = gw.dispatch(refund_action(), None).await.unwrap();
        let (approval_id, approve_url) = match outcome {
            ActionOutcome::PendingApproval {
                approval_id,
                approve_url,
                ..
            } => (approval_id, approve_url),
            other => panic!("expected PendingApproval, got {other:?}"),
        };

        let sig = parse_query_param(&approve_url, "sig").expect("sig param");
        let expires_at: i64 = parse_query_param(&approve_url, "expires_at")
            .expect("expires_at param")
            .parse()
            .expect("expires_at should be an integer");
        let kid = parse_query_param(&approve_url, "kid");

        let result = gw
            .execute_approval(
                "payments",
                "tenant-1",
                &approval_id,
                &sig,
                expires_at,
                kid.as_deref(),
            )
            .await
            .unwrap();
        assert!(
            matches!(result, ActionOutcome::Executed(_)),
            "approved action should execute, got {result:?}"
        );

        let approvals = gw
            .list_pending_approvals("payments", "tenant-1")
            .await
            .unwrap();
        let record = approvals
            .iter()
            .find(|a| a.token == approval_id)
            .expect("approval record should exist");
        assert_eq!(record.status, "approved");
    }

    #[tokio::test]
    async fn approval_execution_is_audited_with_intent_in_compliance_mode() {
        // The post-approval execution path historically emitted NO audit record
        // at all — an approved, side-effecting action left no durable trail. It
        // now writes a pre-execution intent (compliance, fail-closed) AND an
        // outcome record. Both must appear *from the approval*, distinct from
        // whatever the initial dispatch recorded.
        let records = Arc::new(Mutex::new(Vec::new()));
        let gw = GatewayBuilder::new()
            .state(Arc::new(MemoryStateStore::new()))
            .lock(Arc::new(MemoryDistributedLock::new()))
            .rules(vec![approval_rule(3600)])
            .provider(Arc::new(MockProvider::new("payments")))
            .provider(Arc::new(MockProvider::new("slack")))
            .approval_secret(b"test-secret-key-for-approvals!!")
            .external_url("https://test.example.com")
            .audit(Arc::new(TestAudit {
                fail: false,
                records: Arc::clone(&records),
            }))
            .compliance_config(acteon_core::ComplianceConfig::new(
                acteon_core::ComplianceMode::Soc2,
            ))
            .build()
            .expect("gateway should build");

        let outcome = gw.dispatch(refund_action(), None).await.unwrap();
        let (approval_id, approve_url) = match outcome {
            ActionOutcome::PendingApproval {
                approval_id,
                approve_url,
                ..
            } => (approval_id, approve_url),
            other => panic!("expected PendingApproval, got {other:?}"),
        };
        let sig = parse_query_param(&approve_url, "sig").expect("sig param");
        let expires_at: i64 = parse_query_param(&approve_url, "expires_at")
            .expect("expires_at param")
            .parse()
            .expect("expires_at integer");
        let kid = parse_query_param(&approve_url, "kid");

        // Baseline: everything the initial dispatch recorded. In compliance
        // (sync) mode these writes are awaited, so the count is settled here.
        let after_dispatch = records.lock().unwrap().len();

        let result = gw
            .execute_approval(
                "payments",
                "tenant-1",
                &approval_id,
                &sig,
                expires_at,
                kid.as_deref(),
            )
            .await
            .unwrap();
        assert!(
            matches!(result, ActionOutcome::Executed(_)),
            "approved action executes, got {result:?}"
        );

        let recs = records.lock().unwrap();
        let from_approval = &recs[after_dispatch..];
        assert!(
            from_approval.iter().any(|r| r.outcome == "pending"),
            "approval path wrote a pre-execution intent record (compliance fail-closed)",
        );
        assert!(
            from_approval.iter().any(|r| r.outcome == "executed"),
            "approval path wrote a durable execution outcome record (previously emitted none)",
        );
    }

    #[tokio::test]
    async fn approval_intent_write_failure_keeps_approval_retryable() {
        // Fail-closed must NOT strand the approval. If the pre-execution intent
        // cannot be persisted in compliance mode, the record must stay "pending"
        // so a retry can still execute — otherwise a transient audit-store
        // outage would permanently brick the approval (it would re-read as
        // "approved" and fail the `status != "pending"` guard on every retry).
        //
        // Two gateways share one state store: a healthy one creates the approval
        // (its own audit is unset, so dispatch is unaffected), and a
        // compliance-mode gateway with a *failing* audit attempts to execute it.
        let store = Arc::new(MemoryStateStore::new()) as Arc<dyn StateStore>;
        let lock = Arc::new(MemoryDistributedLock::new()) as Arc<dyn DistributedLock>;

        let build = |audit: Option<Arc<dyn acteon_audit::AuditStore>>, compliance: bool| {
            let mut b = GatewayBuilder::new()
                .state(Arc::clone(&store))
                .lock(Arc::clone(&lock))
                .rules(vec![approval_rule(3600)])
                .provider(Arc::new(MockProvider::new("payments")))
                .provider(Arc::new(MockProvider::new("slack")))
                .approval_secret(b"test-secret-key-for-approvals!!")
                .external_url("https://test.example.com");
            if let Some(a) = audit {
                b = b.audit(a);
            }
            if compliance {
                b = b.compliance_config(acteon_core::ComplianceConfig::new(
                    acteon_core::ComplianceMode::Soc2,
                ));
            }
            b.build().expect("gateway should build")
        };

        // Healthy gateway creates the pending approval.
        let creator = build(None, false);
        let outcome = creator.dispatch(refund_action(), None).await.unwrap();
        let (approval_id, approve_url) = match outcome {
            ActionOutcome::PendingApproval {
                approval_id,
                approve_url,
                ..
            } => (approval_id, approve_url),
            other => panic!("expected PendingApproval, got {other:?}"),
        };
        let sig = parse_query_param(&approve_url, "sig").expect("sig param");
        let expires_at: i64 = parse_query_param(&approve_url, "expires_at")
            .expect("expires_at param")
            .parse()
            .expect("expires_at integer");
        let kid = parse_query_param(&approve_url, "kid");

        // Compliance gateway with a failing audit store attempts execution.
        let executor = build(
            Some(Arc::new(TestAudit {
                fail: true,
                records: Arc::new(Mutex::new(Vec::new())),
            })),
            true,
        );
        let err = executor
            .execute_approval(
                "payments",
                "tenant-1",
                &approval_id,
                &sig,
                expires_at,
                kid.as_deref(),
            )
            .await
            .expect_err("intent write failure must fail closed");
        assert!(
            matches!(err, crate::error::GatewayError::AuditWriteFailed(_)),
            "expected AuditWriteFailed, got {err:?}"
        );

        // The crux: the record must remain "pending" (retryable), not stranded
        // as "approved". Before the reorder this read back "approved".
        let rec = executor
            .get_approval_record("payments", "tenant-1", &approval_id)
            .await
            .unwrap()
            .expect("approval record still present");
        assert_eq!(
            rec.status, "pending",
            "approval must stay retryable after an intent-write failure"
        );
    }

    #[tokio::test]
    async fn approval_reject_updates_status() {
        let gw = build_approval_gateway(
            vec![approval_rule(3600)],
            vec![
                Arc::new(MockProvider::new("payments")),
                Arc::new(MockProvider::new("slack")),
            ],
        );

        let outcome = gw.dispatch(refund_action(), None).await.unwrap();
        let (approval_id, reject_url) = match outcome {
            ActionOutcome::PendingApproval {
                approval_id,
                reject_url,
                ..
            } => (approval_id, reject_url),
            other => panic!("expected PendingApproval, got {other:?}"),
        };

        let sig = parse_query_param(&reject_url, "sig").expect("sig param");
        let expires_at: i64 = parse_query_param(&reject_url, "expires_at")
            .expect("expires_at param")
            .parse()
            .expect("expires_at should be an integer");
        let kid = parse_query_param(&reject_url, "kid");

        gw.reject_approval(
            "payments",
            "tenant-1",
            &approval_id,
            &sig,
            expires_at,
            kid.as_deref(),
        )
        .await
        .unwrap();

        let approvals = gw
            .list_pending_approvals("payments", "tenant-1")
            .await
            .unwrap();
        let record = approvals
            .iter()
            .find(|a| a.token == approval_id)
            .expect("approval record should exist");
        assert_eq!(record.status, "rejected");
    }

    #[tokio::test]
    async fn approval_notification_failure_retry_succeeds() {
        let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
        let lock: Arc<dyn DistributedLock> = Arc::new(MemoryDistributedLock::new());

        // Gateway A: FailingMockProvider("slack") — notification will fail.
        let gw_a = build_approval_gateway_with_state(
            vec![approval_rule(3600)],
            vec![
                Arc::new(MockProvider::new("payments")),
                Arc::new(FailingMockProvider::new("slack")),
            ],
            Arc::clone(&store),
            Arc::clone(&lock),
        );

        let outcome = gw_a.dispatch(refund_action(), None).await.unwrap();
        let approval_id = match outcome {
            ActionOutcome::PendingApproval {
                approval_id,
                notification_sent,
                ..
            } => {
                assert!(
                    !notification_sent,
                    "notification should fail with FailingMockProvider"
                );
                approval_id
            }
            other => panic!("expected PendingApproval, got {other:?}"),
        };

        // Gateway B: shares same state, has a working MockProvider("slack").
        let gw_b = build_approval_gateway_with_state(
            vec![approval_rule(3600)],
            vec![
                Arc::new(MockProvider::new("payments")),
                Arc::new(MockProvider::new("slack")),
            ],
            Arc::clone(&store),
            Arc::clone(&lock),
        );

        let retried = gw_b
            .retry_approval_notification("payments", "tenant-1", &approval_id)
            .await
            .unwrap();
        assert!(retried, "retry should succeed with working provider");

        // Calling retry again should return false (already sent).
        let retried_again = gw_b
            .retry_approval_notification("payments", "tenant-1", &approval_id)
            .await
            .unwrap();
        assert!(
            !retried_again,
            "second retry should return false (notification already sent)"
        );
    }

    #[tokio::test]
    async fn approval_expired_link_returns_error() {
        let gw = build_approval_gateway(
            vec![approval_rule(2)],
            vec![
                Arc::new(MockProvider::new("payments")),
                Arc::new(MockProvider::new("slack")),
            ],
        );

        let outcome = gw.dispatch(refund_action(), None).await.unwrap();
        let (approval_id, approve_url) = match outcome {
            ActionOutcome::PendingApproval {
                approval_id,
                approve_url,
                ..
            } => (approval_id, approve_url),
            other => panic!("expected PendingApproval, got {other:?}"),
        };

        let sig = parse_query_param(&approve_url, "sig").expect("sig param");
        let expires_at: i64 = parse_query_param(&approve_url, "expires_at")
            .expect("expires_at param")
            .parse()
            .expect("expires_at should be an integer");
        let kid = parse_query_param(&approve_url, "kid");

        // Wait for the approval to expire (2-second timeout + buffer).
        tokio::time::sleep(Duration::from_secs(3)).await;

        let result = gw
            .execute_approval(
                "payments",
                "tenant-1",
                &approval_id,
                &sig,
                expires_at,
                kid.as_deref(),
            )
            .await;
        assert!(
            result.is_err(),
            "expired approval should return an error, got {result:?}"
        );
    }

    #[tokio::test]
    async fn approval_key_rotation_old_key_still_verifies() {
        use crate::gateway::{ApprovalKey, ApprovalKeySet};

        let old_secret = b"old-secret-key-for-rotation!!!!".to_vec();
        let new_secret = b"new-secret-key-for-rotation!!!!".to_vec();

        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());

        // Build a gateway with only the old key (simulating the previous deployment).
        let old_keys = ApprovalKeySet::new(vec![ApprovalKey {
            kid: "k1".into(),
            secret: old_secret.clone(),
        }]);

        let gw_old = GatewayBuilder::new()
            .state(Arc::clone(&store) as Arc<dyn StateStore>)
            .lock(Arc::clone(&lock) as Arc<dyn DistributedLock>)
            .rules(vec![approval_rule(3600)])
            .provider(Arc::new(MockProvider::new("payments")))
            .provider(Arc::new(MockProvider::new("slack")))
            .approval_keys(old_keys)
            .external_url("https://test.example.com")
            .build()
            .expect("gateway should build");

        // Dispatch to get a signed URL from the old key.
        let outcome = gw_old.dispatch(refund_action(), None).await.unwrap();
        let (approval_id, approve_url) = match outcome {
            ActionOutcome::PendingApproval {
                approval_id,
                approve_url,
                ..
            } => (approval_id, approve_url),
            other => panic!("expected PendingApproval, got {other:?}"),
        };

        let sig = parse_query_param(&approve_url, "sig").expect("sig param");
        let expires_at: i64 = parse_query_param(&approve_url, "expires_at")
            .expect("expires_at param")
            .parse()
            .expect("expires_at should be an integer");
        let kid = parse_query_param(&approve_url, "kid");
        assert_eq!(kid.as_deref(), Some("k1"), "URL should contain kid=k1");

        // Build a new gateway with rotated keys: k2 is current, k1 is still accepted.
        let rotated_keys = ApprovalKeySet::new(vec![
            ApprovalKey {
                kid: "k2".into(),
                secret: new_secret,
            },
            ApprovalKey {
                kid: "k1".into(),
                secret: old_secret,
            },
        ]);

        let gw_new = GatewayBuilder::new()
            .state(store as Arc<dyn StateStore>)
            .lock(lock as Arc<dyn DistributedLock>)
            .rules(vec![approval_rule(3600)])
            .provider(Arc::new(MockProvider::new("payments")))
            .provider(Arc::new(MockProvider::new("slack")))
            .approval_keys(rotated_keys)
            .external_url("https://test.example.com")
            .build()
            .expect("gateway should build");

        // The old-key-signed URL should still verify on the new gateway.
        let result = gw_new
            .execute_approval(
                "payments",
                "tenant-1",
                &approval_id,
                &sig,
                expires_at,
                kid.as_deref(),
            )
            .await
            .unwrap();
        assert!(
            matches!(result, ActionOutcome::Executed(_)),
            "old-key-signed approval should still execute after rotation, got {result:?}"
        );
    }

    #[tokio::test]
    async fn approval_backward_compat_no_kid_in_url() {
        use crate::gateway::ApprovalKeySet;

        let secret = b"compat-test-secret-key-value!!!".to_vec();
        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());

        let keys = ApprovalKeySet::from_single(secret);

        let gw = GatewayBuilder::new()
            .state(Arc::clone(&store) as Arc<dyn StateStore>)
            .lock(Arc::clone(&lock) as Arc<dyn DistributedLock>)
            .rules(vec![approval_rule(3600)])
            .provider(Arc::new(MockProvider::new("payments")))
            .provider(Arc::new(MockProvider::new("slack")))
            .approval_keys(keys)
            .external_url("https://test.example.com")
            .build()
            .expect("gateway should build");

        let outcome = gw.dispatch(refund_action(), None).await.unwrap();
        let (approval_id, approve_url) = match outcome {
            ActionOutcome::PendingApproval {
                approval_id,
                approve_url,
                ..
            } => (approval_id, approve_url),
            other => panic!("expected PendingApproval, got {other:?}"),
        };

        let sig = parse_query_param(&approve_url, "sig").expect("sig param");
        let expires_at: i64 = parse_query_param(&approve_url, "expires_at")
            .expect("expires_at param")
            .parse()
            .expect("expires_at should be an integer");

        // Pass kid as None to simulate a legacy URL without kid parameter.
        let result = gw
            .execute_approval("payments", "tenant-1", &approval_id, &sig, expires_at, None)
            .await
            .unwrap();
        assert!(
            matches!(result, ActionOutcome::Executed(_)),
            "verification with kid=None should succeed by trying all keys, got {result:?}"
        );
    }

    #[tokio::test]
    async fn approval_unknown_kid_rejected() {
        let gw = build_approval_gateway(
            vec![approval_rule(3600)],
            vec![
                Arc::new(MockProvider::new("payments")),
                Arc::new(MockProvider::new("slack")),
            ],
        );

        let outcome = gw.dispatch(refund_action(), None).await.unwrap();
        let (approval_id, approve_url) = match outcome {
            ActionOutcome::PendingApproval {
                approval_id,
                approve_url,
                ..
            } => (approval_id, approve_url),
            other => panic!("expected PendingApproval, got {other:?}"),
        };

        let sig = parse_query_param(&approve_url, "sig").expect("sig param");
        let expires_at: i64 = parse_query_param(&approve_url, "expires_at")
            .expect("expires_at param")
            .parse()
            .expect("expires_at should be an integer");

        // Pass an unknown kid -- verification should fail.
        let result = gw
            .execute_approval(
                "payments",
                "tenant-1",
                &approval_id,
                &sig,
                expires_at,
                Some("bad"),
            )
            .await;
        assert!(
            result.is_err(),
            "unknown kid should cause verification failure, got {result:?}"
        );
    }

    #[test]
    fn approval_keyset_from_single() {
        use crate::gateway::ApprovalKeySet;

        let secret = b"my-secret".to_vec();
        let ks = ApprovalKeySet::from_single(secret.clone());

        assert_eq!(ks.current().kid, "k0");
        assert_eq!(ks.current().secret, secret);
        assert_eq!(ks.all().len(), 1);
        assert!(ks.get("k0").is_some());
        assert!(ks.get("k1").is_none());
    }

    // -- LLM guardrail tests -------------------------------------------------

    fn build_gateway_with_llm(
        rules: Vec<Rule>,
        evaluator: Arc<dyn acteon_llm::LlmEvaluator>,
        fail_open: bool,
    ) -> crate::gateway::Gateway {
        build_gateway_with_llm_policies(rules, evaluator, fail_open, HashMap::new())
    }

    fn build_gateway_with_llm_policies(
        rules: Vec<Rule>,
        evaluator: Arc<dyn acteon_llm::LlmEvaluator>,
        fail_open: bool,
        llm_policies: HashMap<String, String>,
    ) -> crate::gateway::Gateway {
        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());

        GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .rules(rules)
            .provider(Arc::new(MockProvider::new("email")))
            .executor_config(ExecutorConfig {
                max_retries: 0,
                execution_timeout: Duration::from_secs(5),
                max_concurrent: 10,
                ..ExecutorConfig::default()
            })
            .llm_evaluator(evaluator)
            .llm_policy("test policy".to_string())
            .llm_policies(llm_policies)
            .llm_fail_open(fail_open)
            .build()
            .expect("gateway should build")
    }

    #[tokio::test]
    async fn llm_guardrail_blocks_action() {
        let evaluator = Arc::new(acteon_llm::MockLlmEvaluator::denying("unsafe action"));
        let gw = build_gateway_with_llm(vec![], evaluator, true);

        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(
            matches!(outcome, ActionOutcome::Suppressed { ref rule } if rule.contains("LLM guardrail")),
            "LLM deny should produce Suppressed outcome, got {outcome:?}"
        );

        let snap = gw.metrics().snapshot();
        assert_eq!(snap.llm_guardrail_denied, 1);
        assert_eq!(snap.llm_guardrail_allowed, 0);
    }

    #[tokio::test]
    async fn llm_guardrail_allows_action() {
        let evaluator = Arc::new(acteon_llm::MockLlmEvaluator::allowing());
        let gw = build_gateway_with_llm(vec![], evaluator, true);

        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(
            matches!(outcome, ActionOutcome::Executed(_)),
            "LLM allow should let action execute, got {outcome:?}"
        );

        let snap = gw.metrics().snapshot();
        assert_eq!(snap.llm_guardrail_allowed, 1);
        assert_eq!(snap.llm_guardrail_denied, 0);
    }

    #[tokio::test]
    async fn llm_guardrail_skips_already_denied() {
        // Use a FailingLlmEvaluator — if the LLM is actually called, it would
        // produce an error. The test verifies the LLM is never consulted for
        // already-denied actions.
        let evaluator = Arc::new(acteon_llm::FailingLlmEvaluator::new("should not be called"));
        let rules = vec![Rule::new("deny-all", Expr::Bool(true), RuleAction::Deny)];
        let gw = build_gateway_with_llm(rules, evaluator, false);

        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(
            matches!(outcome, ActionOutcome::Suppressed { .. }),
            "already-denied action should stay denied, got {outcome:?}"
        );

        let snap = gw.metrics().snapshot();
        assert_eq!(
            snap.llm_guardrail_errors, 0,
            "LLM should not have been called"
        );
        assert_eq!(snap.llm_guardrail_allowed, 0);
        assert_eq!(snap.llm_guardrail_denied, 0);
    }

    #[tokio::test]
    async fn llm_guardrail_fail_open() {
        let evaluator = Arc::new(acteon_llm::FailingLlmEvaluator::new("service unavailable"));
        let gw = build_gateway_with_llm(vec![], evaluator, true);

        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(
            matches!(outcome, ActionOutcome::Executed(_)),
            "fail-open should allow action on LLM error, got {outcome:?}"
        );

        let snap = gw.metrics().snapshot();
        assert_eq!(snap.llm_guardrail_errors, 1);
    }

    #[tokio::test]
    async fn llm_guardrail_fail_closed() {
        let evaluator = Arc::new(acteon_llm::FailingLlmEvaluator::new("service unavailable"));
        let gw = build_gateway_with_llm(vec![], evaluator, false);

        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(
            matches!(outcome, ActionOutcome::Suppressed { ref rule } if rule.contains("LLM guardrail")),
            "fail-closed should deny action on LLM error, got {outcome:?}"
        );

        let snap = gw.metrics().snapshot();
        assert_eq!(snap.llm_guardrail_errors, 1);
    }

    // -- LLM policy resolution tests ------------------------------------------

    #[tokio::test]
    async fn llm_guardrail_uses_rule_metadata_policy() {
        let evaluator = Arc::new(acteon_llm::CapturingLlmEvaluator::new());
        let mut meta = HashMap::new();
        meta.insert("llm_policy".into(), "Block DROP statements".into());

        let rules =
            vec![Rule::new("guard-sql", Expr::Bool(true), RuleAction::Allow).with_metadata(meta)];

        let gw = build_gateway_with_llm_policies(rules, evaluator.clone(), true, HashMap::new());

        let _ = gw.dispatch(test_action(), None).await.unwrap();
        let policies = evaluator.captured_policies();
        assert_eq!(policies.len(), 1);
        assert_eq!(policies[0], "Block DROP statements");
    }

    #[tokio::test]
    async fn llm_guardrail_uses_action_type_policy() {
        let evaluator = Arc::new(acteon_llm::CapturingLlmEvaluator::new());
        let mut action_policies = HashMap::new();
        action_policies.insert("send_email".into(), "Block spam content".into());

        // No rules with metadata — should fall through to action-type map.
        let gw = build_gateway_with_llm_policies(vec![], evaluator.clone(), true, action_policies);

        let _ = gw.dispatch(test_action(), None).await.unwrap();
        let policies = evaluator.captured_policies();
        assert_eq!(policies.len(), 1);
        assert_eq!(policies[0], "Block spam content");
    }

    #[tokio::test]
    async fn llm_guardrail_falls_back_to_global() {
        let evaluator = Arc::new(acteon_llm::CapturingLlmEvaluator::new());

        // No rule metadata, no action-type map — should use global "test policy".
        let gw = build_gateway_with_llm_policies(vec![], evaluator.clone(), true, HashMap::new());

        let _ = gw.dispatch(test_action(), None).await.unwrap();
        let policies = evaluator.captured_policies();
        assert_eq!(policies.len(), 1);
        assert_eq!(policies[0], "test policy");
    }

    #[tokio::test]
    async fn llm_guardrail_rule_metadata_overrides_action_type() {
        let evaluator = Arc::new(acteon_llm::CapturingLlmEvaluator::new());

        let mut meta = HashMap::new();
        meta.insert("llm_policy".into(), "Rule-level policy".into());
        let rules =
            vec![Rule::new("guard-email", Expr::Bool(true), RuleAction::Allow).with_metadata(meta)];

        let mut action_policies = HashMap::new();
        action_policies.insert("send_email".into(), "Action-type policy".into());

        let gw = build_gateway_with_llm_policies(rules, evaluator.clone(), true, action_policies);

        let _ = gw.dispatch(test_action(), None).await.unwrap();
        let policies = evaluator.captured_policies();
        assert_eq!(policies.len(), 1);
        // Rule metadata should win over action-type policy.
        assert_eq!(policies[0], "Rule-level policy");
    }

    // -- Dry-run tests --------------------------------------------------------

    #[tokio::test]
    async fn dry_run_allow_no_rules() {
        let gw = build_gateway(vec![]);
        let outcome = gw.dispatch_dry_run(test_action(), None).await.unwrap();
        match outcome {
            ActionOutcome::DryRun {
                verdict,
                matched_rule,
                would_be_provider,
            } => {
                assert_eq!(verdict, "allow");
                assert!(matched_rule.is_none());
                assert_eq!(would_be_provider, "email");
            }
            other => panic!("expected DryRun, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn dry_run_suppress() {
        let rules = vec![Rule::new(
            "block-all",
            Expr::Bool(true),
            RuleAction::Suppress,
        )];
        let gw = build_gateway(rules);
        let outcome = gw.dispatch_dry_run(test_action(), None).await.unwrap();
        match outcome {
            ActionOutcome::DryRun {
                verdict,
                matched_rule,
                would_be_provider,
            } => {
                assert_eq!(verdict, "suppress");
                assert_eq!(matched_rule.as_deref(), Some("block-all"));
                assert_eq!(would_be_provider, "email");
            }
            other => panic!("expected DryRun, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn dry_run_reroute() {
        let rules = vec![Rule::new(
            "reroute-sms",
            Expr::Bool(true),
            RuleAction::Reroute {
                target_provider: "sms-fallback".into(),
            },
        )];
        let gw = build_gateway(rules);
        let outcome = gw.dispatch_dry_run(test_action(), None).await.unwrap();
        match outcome {
            ActionOutcome::DryRun {
                verdict,
                matched_rule,
                would_be_provider,
            } => {
                assert_eq!(verdict, "reroute");
                assert_eq!(matched_rule.as_deref(), Some("reroute-sms"));
                assert_eq!(would_be_provider, "sms-fallback");
            }
            other => panic!("expected DryRun, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn dry_run_does_not_execute_provider() {
        let (gw, captured) = build_capturing_gateway(vec![]);
        let outcome = gw.dispatch_dry_run(test_action(), None).await.unwrap();
        assert!(matches!(outcome, ActionOutcome::DryRun { .. }));
        // Provider should NOT have been called.
        assert!(captured.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn dry_run_does_not_record_dedup_key() {
        let rules = vec![Rule::new(
            "dedup",
            Expr::Bool(true),
            RuleAction::Deduplicate {
                ttl_seconds: Some(300),
            },
        )];
        let gw = build_gateway(rules);

        let mut action = test_action();
        action.dedup_key = Some("unique-key".into());

        // Dry-run should return the verdict without recording the dedup key.
        let dry_outcome = gw.dispatch_dry_run(action.clone(), None).await.unwrap();
        match &dry_outcome {
            ActionOutcome::DryRun { verdict, .. } => assert_eq!(verdict, "deduplicate"),
            other => panic!("expected DryRun, got {other:?}"),
        }

        // Normal dispatch should still execute (key was NOT recorded by dry-run).
        let normal_outcome = gw.dispatch(action.clone(), None).await.unwrap();
        assert!(
            matches!(normal_outcome, ActionOutcome::Executed(_)),
            "first normal dispatch should execute because dry-run did not record dedup key"
        );
    }

    #[tokio::test]
    async fn dry_run_batch() {
        let rules = vec![Rule::new(
            "block-all",
            Expr::Bool(true),
            RuleAction::Suppress,
        )];
        let gw = build_gateway(rules);

        let actions = vec![test_action(), test_action()];
        let results = gw.dispatch_batch_dry_run(actions, None).await;
        assert_eq!(results.len(), 2);
        for result in results {
            let outcome = result.unwrap();
            assert!(matches!(outcome, ActionOutcome::DryRun { .. }));
        }
    }

    #[tokio::test]
    async fn dry_run_throttle() {
        let rules = vec![Rule::new(
            "rate-limit",
            Expr::Bool(true),
            RuleAction::Throttle {
                max_count: 100,
                window_seconds: 60,
            },
        )];
        let gw = build_gateway(rules);

        let outcome = gw.dispatch_dry_run(test_action(), None).await.unwrap();
        match outcome {
            ActionOutcome::DryRun {
                verdict,
                matched_rule,
                would_be_provider,
            } => {
                assert_eq!(verdict, "throttle");
                assert_eq!(matched_rule.as_deref(), Some("rate-limit"));
                assert_eq!(would_be_provider, "email");
            }
            other => panic!("expected DryRun, got {other:?}"),
        }
    }

    // -- Circuit breaker integration tests ------------------------------------

    use crate::circuit_breaker::{CircuitBreakerConfig, CircuitState};

    /// Build a gateway with a failing provider and circuit breaker config.
    fn build_circuit_breaker_gateway(cb_config: CircuitBreakerConfig) -> crate::gateway::Gateway {
        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());

        GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .rules(vec![])
            .provider(Arc::new(FailingMockProvider::new("email")))
            .provider(Arc::new(MockProvider::new("sms-fallback")))
            .executor_config(ExecutorConfig {
                max_retries: 0,
                execution_timeout: Duration::from_secs(5),
                max_concurrent: 10,
                ..ExecutorConfig::default()
            })
            .circuit_breaker(cb_config)
            .build()
            .expect("gateway should build")
    }

    /// Build a gateway with a failing primary provider and a healthy fallback,
    /// where the circuit breaker is configured with a fallback provider.
    fn build_circuit_breaker_fallback_gateway(
        cb_config: CircuitBreakerConfig,
    ) -> crate::gateway::Gateway {
        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());

        GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .rules(vec![])
            .provider(Arc::new(FailingMockProvider::new("email")))
            .provider(Arc::new(MockProvider::new("sms-fallback")))
            .executor_config(ExecutorConfig {
                max_retries: 0,
                execution_timeout: Duration::from_secs(5),
                max_concurrent: 10,
                ..ExecutorConfig::default()
            })
            .circuit_breaker_provider("email", cb_config)
            .build()
            .expect("gateway should build")
    }

    #[tokio::test]
    async fn circuit_breaker_opens_after_failures_and_rejects() {
        let config = CircuitBreakerConfig {
            failure_threshold: 2,
            success_threshold: 1,
            recovery_timeout: Duration::from_secs(3600),
            fallback_provider: None,
        };
        let gw = build_circuit_breaker_gateway(config);

        // The provider always fails, so each dispatch records a failure.
        let outcome1 = gw.dispatch(test_action(), None).await.unwrap();
        assert!(matches!(outcome1, ActionOutcome::Failed(_)));

        let outcome2 = gw.dispatch(test_action(), None).await.unwrap();
        assert!(matches!(outcome2, ActionOutcome::Failed(_)));

        // Circuit is now open. Next dispatch should be rejected without
        // calling the provider.
        let outcome3 = gw.dispatch(test_action(), None).await.unwrap();
        match outcome3 {
            ActionOutcome::CircuitOpen {
                provider,
                fallback_chain,
            } => {
                assert_eq!(provider, "email");
                assert!(fallback_chain.is_empty());
            }
            other => panic!("expected CircuitOpen, got {other:?}"),
        }

        let snap = gw.metrics().snapshot();
        assert!(snap.circuit_open >= 1);
    }

    #[tokio::test]
    async fn circuit_breaker_uses_fallback_when_open() {
        let config = CircuitBreakerConfig {
            failure_threshold: 1,
            success_threshold: 1,
            recovery_timeout: Duration::from_secs(3600),
            fallback_provider: Some("sms-fallback".into()),
        };
        let gw = build_circuit_breaker_fallback_gateway(config);

        // Trip the circuit with one failure.
        let outcome1 = gw.dispatch(test_action(), None).await.unwrap();
        assert!(matches!(outcome1, ActionOutcome::Failed(_)));

        // Now circuit is open. Next request should be rerouted to fallback.
        let outcome2 = gw.dispatch(test_action(), None).await.unwrap();
        match outcome2 {
            ActionOutcome::Rerouted {
                original_provider,
                new_provider,
                ..
            } => {
                assert_eq!(original_provider, "email");
                assert_eq!(new_provider, "sms-fallback");
            }
            other => panic!("expected Rerouted via fallback, got {other:?}"),
        }

        let snap = gw.metrics().snapshot();
        assert!(snap.circuit_fallbacks >= 1);
    }

    #[tokio::test]
    async fn circuit_breaker_records_success() {
        let config = CircuitBreakerConfig {
            failure_threshold: 5,
            success_threshold: 1,
            recovery_timeout: Duration::from_secs(60),
            fallback_provider: None,
        };
        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());

        // Use a healthy provider so executions succeed.
        let gw = GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .rules(vec![])
            .provider(Arc::new(MockProvider::new("email")))
            .executor_config(ExecutorConfig {
                max_retries: 0,
                execution_timeout: Duration::from_secs(5),
                max_concurrent: 10,
                ..ExecutorConfig::default()
            })
            .circuit_breaker(config)
            .build()
            .expect("gateway should build");

        // Dispatch several successful actions.
        for _ in 0..5 {
            let outcome = gw.dispatch(test_action(), None).await.unwrap();
            assert!(matches!(outcome, ActionOutcome::Executed(_)));
        }

        // Circuit should still be closed (successes don't trip it).
        let cb_registry = gw.circuit_breakers().expect("should have circuit breakers");
        let cb = cb_registry.get("email").expect("should have email breaker");
        assert_eq!(cb.state().await, CircuitState::Closed);
    }

    #[tokio::test]
    async fn circuit_breaker_does_not_affect_unconfigured_providers() {
        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());

        // Only configure circuit breaker for "sms-fallback", not "email".
        let gw = GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .rules(vec![])
            .provider(Arc::new(MockProvider::new("email")))
            .provider(Arc::new(MockProvider::new("sms-fallback")))
            .executor_config(ExecutorConfig {
                max_retries: 0,
                execution_timeout: Duration::from_secs(5),
                max_concurrent: 10,
                ..ExecutorConfig::default()
            })
            // No circuit breaker configured at all.
            .build()
            .expect("gateway should build");

        // Without circuit breaker, dispatches should always go through.
        for _ in 0..10 {
            let outcome = gw.dispatch(test_action(), None).await.unwrap();
            assert!(matches!(outcome, ActionOutcome::Executed(_)));
        }

        assert!(gw.circuit_breakers().is_none());
    }

    #[tokio::test]
    async fn builder_creates_circuit_breakers_for_all_providers() {
        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());

        let gw = GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .rules(vec![])
            .provider(Arc::new(MockProvider::new("email")))
            .provider(Arc::new(MockProvider::new("sms-fallback")))
            .provider(Arc::new(MockProvider::new("webhook")))
            .circuit_breaker(CircuitBreakerConfig::default())
            .build()
            .expect("gateway should build");

        let registry = gw.circuit_breakers().expect("should have registry");
        assert_eq!(registry.len(), 3);
        assert!(registry.get("email").is_some());
        assert!(registry.get("sms-fallback").is_some());
        assert!(registry.get("webhook").is_some());
    }

    #[tokio::test]
    async fn builder_applies_per_provider_override() {
        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());

        let custom = CircuitBreakerConfig {
            failure_threshold: 10,
            success_threshold: 3,
            recovery_timeout: Duration::from_secs(120),
            fallback_provider: Some("webhook".into()),
        };

        let gw = GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .rules(vec![])
            .provider(Arc::new(MockProvider::new("email")))
            .provider(Arc::new(MockProvider::new("webhook")))
            .circuit_breaker(CircuitBreakerConfig::default())
            .circuit_breaker_provider("email", custom)
            .build()
            .expect("gateway should build");

        let registry = gw.circuit_breakers().expect("should have registry");
        let email_cb = registry.get("email").expect("should have email breaker");
        assert_eq!(email_cb.config().failure_threshold, 10);
        assert_eq!(email_cb.config().success_threshold, 3);
        assert_eq!(
            email_cb.config().fallback_provider.as_deref(),
            Some("webhook")
        );

        // Webhook should have default config.
        let webhook_cb = registry
            .get("webhook")
            .expect("should have webhook breaker");
        assert_eq!(webhook_cb.config().failure_threshold, 5); // default
    }

    #[tokio::test]
    async fn circuit_breaker_half_open_allows_probe_then_reopens() {
        let config = CircuitBreakerConfig {
            failure_threshold: 1,
            success_threshold: 1,
            recovery_timeout: Duration::ZERO, // Immediate transition for testing
            fallback_provider: None,
        };
        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());

        // Use a failing provider to trip the circuit.
        let gw = GatewayBuilder::new()
            .state(store.clone())
            .lock(lock.clone())
            .rules(vec![])
            .provider(Arc::new(FailingMockProvider::new("email")))
            .provider(Arc::new(MockProvider::new("sms-fallback")))
            .executor_config(ExecutorConfig {
                max_retries: 0,
                execution_timeout: Duration::from_secs(5),
                max_concurrent: 10,
                ..ExecutorConfig::default()
            })
            .circuit_breaker(config)
            .build()
            .expect("gateway should build");

        // Trip the circuit.
        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(matches!(outcome, ActionOutcome::Failed(_)));

        let registry = gw.circuit_breakers().expect("should have registry");
        let cb = registry.get("email").expect("should have email breaker");
        assert_eq!(cb.state().await, CircuitState::Open);

        // With recovery_timeout=ZERO, the next dispatch transitions to
        // HalfOpen internally, allows the probe (provider still fails),
        // and records the failure -> back to Open.
        let outcome2 = gw.dispatch(test_action(), None).await.unwrap();
        assert!(matches!(outcome2, ActionOutcome::Failed(_)));
        assert_eq!(cb.state().await, CircuitState::Open);

        // While a probe is NOT in flight, the next dispatch can try again.
        // The probe failed above which cleared probe_in_flight, so another
        // dispatch will attempt another probe.
        let outcome3 = gw.dispatch(test_action(), None).await.unwrap();
        assert!(matches!(outcome3, ActionOutcome::Failed(_)));
        assert_eq!(cb.state().await, CircuitState::Open);
    }

    #[tokio::test]
    async fn circuit_breaker_multiple_providers_independent() {
        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());

        let config = CircuitBreakerConfig {
            failure_threshold: 1,
            success_threshold: 1,
            recovery_timeout: Duration::from_secs(3600),
            fallback_provider: None,
        };

        // email always fails, sms-fallback always succeeds.
        let gw = GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .rules(vec![])
            .provider(Arc::new(FailingMockProvider::new("email")))
            .provider(Arc::new(MockProvider::new("sms-fallback")))
            .executor_config(ExecutorConfig {
                max_retries: 0,
                execution_timeout: Duration::from_secs(5),
                max_concurrent: 10,
                ..ExecutorConfig::default()
            })
            .circuit_breaker(config)
            .build()
            .expect("gateway should build");

        // Trip the email circuit.
        let mut action = test_action();
        let outcome = gw.dispatch(action.clone(), None).await.unwrap();
        assert!(matches!(outcome, ActionOutcome::Failed(_)));

        // Email circuit is open.
        let registry = gw.circuit_breakers().expect("should have registry");
        assert_eq!(
            registry.get("email").unwrap().state().await,
            CircuitState::Open
        );

        // sms-fallback circuit should still be closed.
        assert_eq!(
            registry.get("sms-fallback").unwrap().state().await,
            CircuitState::Closed
        );

        // Dispatch to sms-fallback should succeed.
        action.provider = "sms-fallback".into();
        let outcome2 = gw.dispatch(action, None).await.unwrap();
        assert!(matches!(outcome2, ActionOutcome::Executed(_)));

        // sms-fallback circuit still closed.
        assert_eq!(
            registry.get("sms-fallback").unwrap().state().await,
            CircuitState::Closed
        );
    }

    #[tokio::test]
    async fn circuit_breaker_multi_level_fallback() {
        // A→B→C: A and B are open, C is healthy. Should reroute to C.
        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());

        let gw = GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .rules(vec![])
            .provider(Arc::new(FailingMockProvider::new("provider-a")))
            .provider(Arc::new(FailingMockProvider::new("provider-b")))
            .provider(Arc::new(MockProvider::new("provider-c")))
            .executor_config(ExecutorConfig {
                max_retries: 0,
                execution_timeout: Duration::from_secs(5),
                max_concurrent: 10,
                ..ExecutorConfig::default()
            })
            .circuit_breaker_provider(
                "provider-a",
                CircuitBreakerConfig {
                    failure_threshold: 1,
                    success_threshold: 1,
                    recovery_timeout: Duration::from_secs(3600),
                    fallback_provider: Some("provider-b".into()),
                },
            )
            .circuit_breaker_provider(
                "provider-b",
                CircuitBreakerConfig {
                    failure_threshold: 1,
                    success_threshold: 1,
                    recovery_timeout: Duration::from_secs(3600),
                    fallback_provider: Some("provider-c".into()),
                },
            )
            .build()
            .expect("gateway should build");

        // Trip A's circuit.
        let mut action = test_action();
        action.provider = "provider-a".into();
        let outcome = gw.dispatch(action.clone(), None).await.unwrap();
        assert!(matches!(outcome, ActionOutcome::Failed(_)));

        // Trip B's circuit.
        action.provider = "provider-b".into();
        let outcome = gw.dispatch(action.clone(), None).await.unwrap();
        assert!(matches!(outcome, ActionOutcome::Failed(_)));

        // Now dispatch to A. A is open, B is open, C is healthy → reroute to C.
        action.provider = "provider-a".into();
        let outcome = gw.dispatch(action, None).await.unwrap();
        match outcome {
            ActionOutcome::Rerouted {
                original_provider,
                new_provider,
                ..
            } => {
                assert_eq!(original_provider, "provider-a");
                assert_eq!(new_provider, "provider-c");
            }
            other => panic!("expected Rerouted to provider-c, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn circuit_breaker_full_chain_exhausted() {
        // A→B→C: all three are open. Should return CircuitOpen with full chain.
        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());

        let gw = GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .rules(vec![])
            .provider(Arc::new(FailingMockProvider::new("provider-a")))
            .provider(Arc::new(FailingMockProvider::new("provider-b")))
            .provider(Arc::new(FailingMockProvider::new("provider-c")))
            .executor_config(ExecutorConfig {
                max_retries: 0,
                execution_timeout: Duration::from_secs(5),
                max_concurrent: 10,
                ..ExecutorConfig::default()
            })
            .circuit_breaker_provider(
                "provider-a",
                CircuitBreakerConfig {
                    failure_threshold: 1,
                    success_threshold: 1,
                    recovery_timeout: Duration::from_secs(3600),
                    fallback_provider: Some("provider-b".into()),
                },
            )
            .circuit_breaker_provider(
                "provider-b",
                CircuitBreakerConfig {
                    failure_threshold: 1,
                    success_threshold: 1,
                    recovery_timeout: Duration::from_secs(3600),
                    fallback_provider: Some("provider-c".into()),
                },
            )
            .circuit_breaker_provider(
                "provider-c",
                CircuitBreakerConfig {
                    failure_threshold: 1,
                    success_threshold: 1,
                    recovery_timeout: Duration::from_secs(3600),
                    fallback_provider: None,
                },
            )
            .build()
            .expect("gateway should build");

        // Trip all three circuits.
        let mut action = test_action();
        for name in ["provider-a", "provider-b", "provider-c"] {
            action.provider = name.into();
            let outcome = gw.dispatch(action.clone(), None).await.unwrap();
            assert!(matches!(outcome, ActionOutcome::Failed(_)));
        }

        // Dispatch to A. Entire chain is open → CircuitOpen.
        action.provider = "provider-a".into();
        let outcome = gw.dispatch(action, None).await.unwrap();
        match outcome {
            ActionOutcome::CircuitOpen {
                provider,
                fallback_chain,
            } => {
                assert_eq!(provider, "provider-a");
                assert_eq!(fallback_chain, vec!["provider-b", "provider-c"]);
            }
            other => panic!("expected CircuitOpen with full chain, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn circuit_breaker_long_fallback_chain() {
        // A→B→C→D: A, B, C open; D healthy. Should reroute to D.
        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());

        let gw = GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .rules(vec![])
            .provider(Arc::new(FailingMockProvider::new("region-us")))
            .provider(Arc::new(FailingMockProvider::new("region-eu")))
            .provider(Arc::new(FailingMockProvider::new("region-ap")))
            .provider(Arc::new(MockProvider::new("region-backup")))
            .executor_config(ExecutorConfig {
                max_retries: 0,
                execution_timeout: Duration::from_secs(5),
                max_concurrent: 10,
                ..ExecutorConfig::default()
            })
            .circuit_breaker_provider(
                "region-us",
                CircuitBreakerConfig {
                    failure_threshold: 1,
                    success_threshold: 1,
                    recovery_timeout: Duration::from_secs(3600),
                    fallback_provider: Some("region-eu".into()),
                },
            )
            .circuit_breaker_provider(
                "region-eu",
                CircuitBreakerConfig {
                    failure_threshold: 1,
                    success_threshold: 1,
                    recovery_timeout: Duration::from_secs(3600),
                    fallback_provider: Some("region-ap".into()),
                },
            )
            .circuit_breaker_provider(
                "region-ap",
                CircuitBreakerConfig {
                    failure_threshold: 1,
                    success_threshold: 1,
                    recovery_timeout: Duration::from_secs(3600),
                    fallback_provider: Some("region-backup".into()),
                },
            )
            .build()
            .expect("gateway should build");

        // Trip first three circuits.
        let mut action = test_action();
        for name in ["region-us", "region-eu", "region-ap"] {
            action.provider = name.into();
            let outcome = gw.dispatch(action.clone(), None).await.unwrap();
            assert!(matches!(outcome, ActionOutcome::Failed(_)));
        }

        // Dispatch to region-us → should cascade to region-backup.
        action.provider = "region-us".into();
        let outcome = gw.dispatch(action, None).await.unwrap();
        match outcome {
            ActionOutcome::Rerouted {
                original_provider,
                new_provider,
                ..
            } => {
                assert_eq!(original_provider, "region-us");
                assert_eq!(new_provider, "region-backup");
            }
            other => panic!("expected Rerouted to region-backup, got {other:?}"),
        }
    }

    // -- Stream broadcast tests -----------------------------------------------

    use acteon_core::stream::StreamEventType;

    #[tokio::test]
    async fn dispatch_emits_stream_event_on_allow() {
        let gw = build_gateway(vec![]);
        let mut rx = gw.stream_tx().subscribe();

        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(matches!(outcome, ActionOutcome::Executed(_)));

        let event = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("should receive within timeout")
            .expect("broadcast should not be closed");

        assert_eq!(event.namespace, "notifications");
        assert_eq!(event.tenant, "tenant-1");
        assert_eq!(event.action_type.as_deref(), Some("send_email"));
        assert!(event.action_id.is_some());
        match event.event_type {
            StreamEventType::ActionDispatched { outcome, provider } => {
                assert_eq!(provider, "email");
                assert!(matches!(outcome, ActionOutcome::Executed(_)));
            }
            other => panic!("expected ActionDispatched, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn dispatch_emits_stream_event_on_suppress() {
        let rules = vec![Rule::new(
            "block-all",
            Expr::Bool(true),
            RuleAction::Suppress,
        )];
        let gw = build_gateway(rules);
        let mut rx = gw.stream_tx().subscribe();

        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(matches!(outcome, ActionOutcome::Suppressed { .. }));

        let event = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("should receive within timeout")
            .expect("broadcast should not be closed");

        match event.event_type {
            StreamEventType::ActionDispatched { outcome, .. } => {
                assert!(matches!(outcome, ActionOutcome::Suppressed { .. }));
            }
            other => panic!("expected ActionDispatched, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn dispatch_emits_stream_event_on_reroute() {
        let rules = vec![Rule::new(
            "reroute-sms",
            Expr::Bool(true),
            RuleAction::Reroute {
                target_provider: "sms-fallback".into(),
            },
        )];
        let gw = build_gateway(rules);
        let mut rx = gw.stream_tx().subscribe();

        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(matches!(outcome, ActionOutcome::Rerouted { .. }));

        let event = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("should receive within timeout")
            .expect("broadcast should not be closed");

        match event.event_type {
            StreamEventType::ActionDispatched { outcome, .. } => {
                assert!(matches!(outcome, ActionOutcome::Rerouted { .. }));
            }
            other => panic!("expected ActionDispatched, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn dispatch_emits_stream_event_on_throttle() {
        let rules = vec![Rule::new(
            "rate-limit",
            Expr::Bool(true),
            RuleAction::Throttle {
                max_count: 0,
                window_seconds: 60,
            },
        )];
        let gw = build_gateway(rules);
        let mut rx = gw.stream_tx().subscribe();

        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(matches!(outcome, ActionOutcome::Throttled { .. }));

        let event = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("should receive within timeout")
            .expect("broadcast should not be closed");

        match event.event_type {
            StreamEventType::ActionDispatched { outcome, .. } => {
                assert!(matches!(outcome, ActionOutcome::Throttled { .. }));
            }
            other => panic!("expected ActionDispatched, got {other:?}"),
        }
    }

    // -- Scheduled action tests ------------------------------------------------

    #[tokio::test]
    async fn dispatch_schedule_returns_scheduled_outcome() {
        let rules = vec![Rule::new(
            "delay-send",
            Expr::Bool(true),
            RuleAction::Schedule { delay_seconds: 60 },
        )];
        let gw = build_gateway(rules);
        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        match outcome {
            ActionOutcome::Scheduled {
                ref action_id,
                scheduled_for,
            } => {
                assert!(!action_id.is_empty(), "action_id should not be empty");
                // scheduled_for should be roughly 60 seconds in the future
                let now = chrono::Utc::now();
                let diff = (scheduled_for - now).num_seconds();
                assert!(
                    (55..=65).contains(&diff),
                    "scheduled_for should be ~60s in the future, got {diff}s"
                );
            }
            other => panic!("expected Scheduled, got {other:?}"),
        }

        let snap = gw.metrics().snapshot();
        assert_eq!(snap.dispatched, 1);
        assert_eq!(snap.scheduled, 1);
        assert_eq!(snap.executed, 0);
    }

    #[tokio::test]
    async fn dispatch_schedule_stores_state() {
        let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
        let lock: Arc<dyn DistributedLock> = Arc::new(MemoryDistributedLock::new());

        let rules = vec![Rule::new(
            "delay-send",
            Expr::Bool(true),
            RuleAction::Schedule { delay_seconds: 120 },
        )];

        let gw = GatewayBuilder::new()
            .state(Arc::clone(&store))
            .lock(lock)
            .rules(rules)
            .provider(Arc::new(MockProvider::new("email")))
            .executor_config(ExecutorConfig {
                max_retries: 0,
                execution_timeout: Duration::from_secs(5),
                max_concurrent: 10,
                ..ExecutorConfig::default()
            })
            .build()
            .expect("gateway should build");

        let action = test_action();
        let outcome = gw.dispatch(action.clone(), None).await.unwrap();

        let action_id = match &outcome {
            ActionOutcome::Scheduled { action_id, .. } => action_id.clone(),
            other => panic!("expected Scheduled, got {other:?}"),
        };

        // Verify the scheduled action data was stored
        let sched_key = acteon_state::StateKey::new(
            "notifications",
            "tenant-1",
            acteon_state::KeyKind::ScheduledAction,
            &action_id,
        );
        let data = store.get(&sched_key).await.unwrap();
        assert!(
            data.is_some(),
            "scheduled action data should exist in state store"
        );

        let parsed: serde_json::Value = serde_json::from_str(&data.unwrap()).unwrap();
        assert_eq!(parsed["action_id"].as_str().unwrap(), action_id);
        assert!(parsed["action"].is_object());
        assert!(parsed["scheduled_for"].is_string());
        assert!(parsed["created_at"].is_string());

        // Verify the pending scheduled index was stored
        let pending_key = acteon_state::StateKey::new(
            "notifications",
            "tenant-1",
            acteon_state::KeyKind::PendingScheduled,
            &action_id,
        );
        let pending_data = store.get(&pending_key).await.unwrap();
        assert!(
            pending_data.is_some(),
            "pending scheduled index should exist"
        );
    }

    #[tokio::test]
    async fn dispatch_schedule_zero_delay_errors() {
        let rules = vec![Rule::new(
            "bad-delay",
            Expr::Bool(true),
            RuleAction::Schedule { delay_seconds: 0 },
        )];
        let gw = build_gateway(rules);
        let result = gw.dispatch(test_action(), None).await;
        assert!(result.is_err(), "zero delay should produce an error");
        let err_msg = result.unwrap_err().to_string();
        assert!(
            err_msg.contains("at least 1 second"),
            "error should mention minimum delay: {err_msg}"
        );
    }

    #[tokio::test]
    async fn dispatch_schedule_exceeds_max_delay_errors() {
        // 8 days > 7 days max
        let rules = vec![Rule::new(
            "too-long",
            Expr::Bool(true),
            RuleAction::Schedule {
                delay_seconds: 8 * 24 * 60 * 60,
            },
        )];
        let gw = build_gateway(rules);
        let result = gw.dispatch(test_action(), None).await;
        assert!(
            result.is_err(),
            "exceeding max delay should produce an error"
        );
        let err_msg = result.unwrap_err().to_string();
        assert!(
            err_msg.contains("exceeds maximum"),
            "error should mention maximum: {err_msg}"
        );
    }

    #[tokio::test]
    async fn dispatch_schedule_max_boundary_succeeds() {
        // Exactly 7 days should succeed
        let rules = vec![Rule::new(
            "max-delay",
            Expr::Bool(true),
            RuleAction::Schedule {
                delay_seconds: 7 * 24 * 60 * 60,
            },
        )];
        let gw = build_gateway(rules);
        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(
            matches!(outcome, ActionOutcome::Scheduled { .. }),
            "exactly 7 days should succeed"
        );
    }

    #[tokio::test]
    async fn dispatch_schedule_prevents_reschedule() {
        let rules = vec![Rule::new(
            "delay",
            Expr::Bool(true),
            RuleAction::Schedule { delay_seconds: 60 },
        )];
        let gw = build_gateway(rules);

        // Simulate an action that was already dispatched by the scheduler
        let mut action = test_action();
        let payload = action.payload.as_object_mut().unwrap();
        payload.insert(
            "_scheduled_dispatch".to_string(),
            serde_json::Value::Bool(true),
        );

        let result = gw.dispatch(action, None).await;
        assert!(
            result.is_err(),
            "re-scheduling an already-scheduled action should fail"
        );
        let err_msg = result.unwrap_err().to_string();
        assert!(
            err_msg.contains("re-schedule"),
            "error should mention re-schedule: {err_msg}"
        );
    }

    #[tokio::test]
    async fn dispatch_schedule_emits_stream_event() {
        let rules = vec![Rule::new(
            "delay-send",
            Expr::Bool(true),
            RuleAction::Schedule { delay_seconds: 30 },
        )];
        let gw = build_gateway(rules);
        let mut rx = gw.stream_tx().subscribe();

        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(matches!(outcome, ActionOutcome::Scheduled { .. }));

        let event = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("should receive within timeout")
            .expect("broadcast should not be closed");

        match event.event_type {
            acteon_core::StreamEventType::ActionDispatched { outcome, .. } => {
                assert!(matches!(outcome, ActionOutcome::Scheduled { .. }));
            }
            other => panic!("expected ActionDispatched, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn dispatch_schedule_unique_action_ids() {
        let rules = vec![Rule::new(
            "delay",
            Expr::Bool(true),
            RuleAction::Schedule { delay_seconds: 60 },
        )];
        let gw = build_gateway(rules);

        let mut ids = Vec::new();
        for _ in 0..10 {
            let outcome = gw.dispatch(test_action(), None).await.unwrap();
            if let ActionOutcome::Scheduled { action_id, .. } = outcome {
                ids.push(action_id);
            }
        }
        // All IDs should be unique
        let unique: std::collections::HashSet<_> = ids.iter().collect();
        assert_eq!(
            unique.len(),
            10,
            "all scheduled action IDs should be unique"
        );
    }

    #[tokio::test]
    async fn dispatch_schedule_metrics_increment() {
        let rules = vec![Rule::new(
            "delay",
            Expr::Bool(true),
            RuleAction::Schedule { delay_seconds: 10 },
        )];
        let gw = build_gateway(rules);

        for _ in 0..5 {
            let _ = gw.dispatch(test_action(), None).await.unwrap();
        }

        let snap = gw.metrics().snapshot();
        assert_eq!(snap.dispatched, 5);
        assert_eq!(snap.scheduled, 5);
        assert_eq!(snap.executed, 0);
        assert_eq!(snap.suppressed, 0);
    }

    #[tokio::test]
    async fn dry_run_does_not_emit_stream_event() {
        let gw = build_gateway(vec![]);
        let mut rx = gw.stream_tx().subscribe();

        let outcome = gw.dispatch_dry_run(test_action(), None).await.unwrap();
        assert!(matches!(outcome, ActionOutcome::DryRun { .. }));

        // No event should be emitted for dry-run.
        let result = tokio::time::timeout(Duration::from_millis(100), rx.recv()).await;
        assert!(result.is_err(), "dry-run should not emit a stream event");
    }

    #[tokio::test]
    async fn multiple_subscribers_receive_same_event() {
        let gw = build_gateway(vec![]);
        let mut rx1 = gw.stream_tx().subscribe();
        let mut rx2 = gw.stream_tx().subscribe();
        let mut rx3 = gw.stream_tx().subscribe();

        let _ = gw.dispatch(test_action(), None).await.unwrap();

        for (i, rx) in [&mut rx1, &mut rx2, &mut rx3].iter_mut().enumerate() {
            let event = tokio::time::timeout(Duration::from_secs(1), rx.recv())
                .await
                .unwrap_or_else(|_| panic!("subscriber {i} should receive within timeout"))
                .unwrap_or_else(|_| panic!("subscriber {i} should not see closed channel"));
            assert_eq!(event.namespace, "notifications");
        }
    }

    #[tokio::test]
    async fn no_subscriber_does_not_block_dispatch() {
        let gw = build_gateway(vec![]);
        // No subscribers at all -- dispatch should still succeed.
        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(matches!(outcome, ActionOutcome::Executed(_)));
    }

    #[tokio::test]
    async fn stream_event_id_is_unique_per_dispatch() {
        let gw = build_gateway(vec![]);
        let mut rx = gw.stream_tx().subscribe();

        let _ = gw.dispatch(test_action(), None).await.unwrap();
        let _ = gw.dispatch(test_action(), None).await.unwrap();

        let event1 = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        let event2 = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();

        assert_ne!(
            event1.id, event2.id,
            "each stream event should have a unique id"
        );
    }

    #[tokio::test]
    async fn stream_event_carries_correct_action_metadata() {
        let gw = build_gateway(vec![]);
        let mut rx = gw.stream_tx().subscribe();

        let action = Action::new(
            "payments",
            "tenant-42",
            "email",
            "process_payment",
            serde_json::json!({"amount": 100}),
        );
        let action_id = action.id.to_string();

        let _ = gw.dispatch(action, None).await.unwrap();

        let event = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();

        assert_eq!(event.namespace, "payments");
        assert_eq!(event.tenant, "tenant-42");
        assert_eq!(event.action_type.as_deref(), Some("process_payment"));
        assert_eq!(event.action_id.as_deref(), Some(action_id.as_str()));
    }

    #[tokio::test]
    async fn broadcast_lagged_subscriber_gets_error() {
        // Build a gateway with a very small buffer.
        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());
        let gw = GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .provider(Arc::new(MockProvider::new("email")))
            .executor_config(ExecutorConfig {
                max_retries: 0,
                execution_timeout: Duration::from_secs(5),
                max_concurrent: 10,
                ..ExecutorConfig::default()
            })
            .stream_buffer_size(2)
            .build()
            .expect("gateway should build");

        let mut rx = gw.stream_tx().subscribe();

        // Dispatch more events than the buffer can hold.
        for _ in 0..5 {
            let _ = gw.dispatch(test_action(), None).await.unwrap();
        }

        // The slow subscriber should see a Lagged error.
        let mut saw_lagged = false;
        for _ in 0..5 {
            match rx.try_recv() {
                Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {
                    saw_lagged = true;
                    break;
                }
                Ok(_) => continue,
                Err(tokio::sync::broadcast::error::TryRecvError::Empty) => break,
                Err(tokio::sync::broadcast::error::TryRecvError::Closed) => break,
            }
        }
        assert!(saw_lagged, "slow subscriber should experience lagged error");
    }

    // -- resolve_next_step tests -----------------------------------------------

    mod resolve_next_step_tests {
        use std::collections::HashMap;

        use acteon_core::chain::{
            BranchCondition, BranchOperator, ChainConfig, ChainStepConfig, StepResult,
        };
        use chrono::Utc;

        use crate::gateway::Gateway;

        fn make_step_result(success: bool, body: Option<serde_json::Value>) -> StepResult {
            StepResult {
                step_name: "test".into(),
                success,
                response_body: body,
                error: None,
                completed_at: Utc::now(),
                attempt: None,
                started_at: None,
            }
        }

        /// Helper to build the step index map from a config (mirrors the cached
        /// map that `Gateway::build()` pre-computes).
        fn index_map(config: &ChainConfig) -> HashMap<String, usize> {
            config.step_index_map()
        }

        #[test]
        fn linear_chain_returns_next_sequential_index() {
            let config = ChainConfig::new("linear")
                .with_step(ChainStepConfig::new("a", "p", "t", serde_json::json!({})))
                .with_step(ChainStepConfig::new("b", "p", "t", serde_json::json!({})))
                .with_step(ChainStepConfig::new("c", "p", "t", serde_json::json!({})));
            let result = make_step_result(true, None);
            let map = index_map(&config);

            assert_eq!(
                Gateway::resolve_next_step(&config, 0, &result, &map),
                Some(1)
            );
            assert_eq!(
                Gateway::resolve_next_step(&config, 1, &result, &map),
                Some(2)
            );
        }

        #[test]
        fn branch_condition_matches_returns_target_index() {
            let config = ChainConfig::new("branching")
                .with_step(
                    ChainStepConfig::new("check", "p", "t", serde_json::json!({})).with_branch(
                        BranchCondition::new(
                            "success",
                            BranchOperator::Eq,
                            Some(serde_json::json!(true)),
                            "handle_success",
                        ),
                    ),
                )
                .with_step(ChainStepConfig::new(
                    "handle_failure",
                    "p",
                    "t",
                    serde_json::json!({}),
                ))
                .with_step(ChainStepConfig::new(
                    "handle_success",
                    "p",
                    "t",
                    serde_json::json!({}),
                ));

            let result = make_step_result(true, None);
            let map = index_map(&config);
            // Branch matches success==true, so target is "handle_success" at index 2.
            assert_eq!(
                Gateway::resolve_next_step(&config, 0, &result, &map),
                Some(2)
            );
        }

        #[test]
        fn multiple_branches_first_match_wins() {
            let config = ChainConfig::new("multi-branch")
                .with_step(
                    ChainStepConfig::new("check", "p", "t", serde_json::json!({}))
                        .with_branch(BranchCondition::new(
                            "body.status",
                            BranchOperator::Eq,
                            Some(serde_json::json!("critical")),
                            "escalate",
                        ))
                        .with_branch(BranchCondition::new(
                            "body.status",
                            BranchOperator::Eq,
                            Some(serde_json::json!("warning")),
                            "warn",
                        ))
                        .with_branch(BranchCondition::new(
                            "body.status",
                            BranchOperator::Exists,
                            None,
                            "log",
                        )),
                )
                .with_step(ChainStepConfig::new(
                    "escalate",
                    "p",
                    "t",
                    serde_json::json!({}),
                ))
                .with_step(ChainStepConfig::new(
                    "warn",
                    "p",
                    "t",
                    serde_json::json!({}),
                ))
                .with_step(ChainStepConfig::new("log", "p", "t", serde_json::json!({})));

            let map = index_map(&config);
            // status is "warning" — first branch (critical) does NOT match,
            // second branch (warning) matches, so target is "warn" at index 2.
            let result = make_step_result(true, Some(serde_json::json!({"status": "warning"})));
            assert_eq!(
                Gateway::resolve_next_step(&config, 0, &result, &map),
                Some(2)
            );

            // status is "info" — no exact match, but "exists" matches, so "log" at index 3.
            let result_info = make_step_result(true, Some(serde_json::json!({"status": "info"})));
            assert_eq!(
                Gateway::resolve_next_step(&config, 0, &result_info, &map),
                Some(3)
            );
        }

        #[test]
        fn no_branch_matches_uses_default_next() {
            let config = ChainConfig::new("default-next")
                .with_step(
                    ChainStepConfig::new("check", "p", "t", serde_json::json!({}))
                        .with_branch(BranchCondition::new(
                            "body.status",
                            BranchOperator::Eq,
                            Some(serde_json::json!("critical")),
                            "escalate",
                        ))
                        .with_default_next("fallback"),
                )
                .with_step(ChainStepConfig::new(
                    "escalate",
                    "p",
                    "t",
                    serde_json::json!({}),
                ))
                .with_step(ChainStepConfig::new(
                    "fallback",
                    "p",
                    "t",
                    serde_json::json!({}),
                ));

            let map = index_map(&config);
            // status is "ok" — branch does not match, so default_next = "fallback" at index 2.
            let result = make_step_result(true, Some(serde_json::json!({"status": "ok"})));
            assert_eq!(
                Gateway::resolve_next_step(&config, 0, &result, &map),
                Some(2)
            );
        }

        #[test]
        fn no_branch_matches_no_default_next_falls_through_to_sequential() {
            let config = ChainConfig::new("no-default")
                .with_step(
                    ChainStepConfig::new("check", "p", "t", serde_json::json!({})).with_branch(
                        BranchCondition::new(
                            "body.status",
                            BranchOperator::Eq,
                            Some(serde_json::json!("critical")),
                            "escalate",
                        ),
                    ),
                )
                .with_step(ChainStepConfig::new(
                    "next_sequential",
                    "p",
                    "t",
                    serde_json::json!({}),
                ))
                .with_step(ChainStepConfig::new(
                    "escalate",
                    "p",
                    "t",
                    serde_json::json!({}),
                ));

            let map = index_map(&config);
            // No branch matches and no default_next — falls through to sequential (index 1).
            let result = make_step_result(true, Some(serde_json::json!({"status": "ok"})));
            assert_eq!(
                Gateway::resolve_next_step(&config, 0, &result, &map),
                Some(1)
            );
        }

        #[test]
        fn final_step_no_branches_returns_none() {
            let config = ChainConfig::new("linear")
                .with_step(ChainStepConfig::new("a", "p", "t", serde_json::json!({})))
                .with_step(ChainStepConfig::new("b", "p", "t", serde_json::json!({})));

            let result = make_step_result(true, None);
            let map = index_map(&config);
            // At the last step (index 1), sequential next would be 2 which is out of bounds.
            assert_eq!(Gateway::resolve_next_step(&config, 1, &result, &map), None);
        }

        #[test]
        fn final_step_with_branch_to_earlier_step_returns_target() {
            let config = ChainConfig::new("branch-back")
                .with_step(ChainStepConfig::new(
                    "start",
                    "p",
                    "t",
                    serde_json::json!({}),
                ))
                .with_step(
                    ChainStepConfig::new("end", "p", "t", serde_json::json!({})).with_branch(
                        BranchCondition::new(
                            "success",
                            BranchOperator::Eq,
                            Some(serde_json::json!(true)),
                            "start",
                        ),
                    ),
                );

            let result = make_step_result(true, None);
            let map = index_map(&config);
            // At the last step, branch matches → jumps back to "start" at index 0.
            assert_eq!(
                Gateway::resolve_next_step(&config, 1, &result, &map),
                Some(0)
            );
        }

        #[test]
        fn branch_with_success_true_evaluates_correctly() {
            let config = ChainConfig::new("success-branch")
                .with_step(
                    ChainStepConfig::new("check", "p", "t", serde_json::json!({}))
                        .with_branch(BranchCondition::new(
                            "success",
                            BranchOperator::Eq,
                            Some(serde_json::json!(true)),
                            "ok_path",
                        ))
                        .with_branch(BranchCondition::new(
                            "success",
                            BranchOperator::Eq,
                            Some(serde_json::json!(false)),
                            "err_path",
                        )),
                )
                .with_step(ChainStepConfig::new(
                    "ok_path",
                    "p",
                    "t",
                    serde_json::json!({}),
                ))
                .with_step(ChainStepConfig::new(
                    "err_path",
                    "p",
                    "t",
                    serde_json::json!({}),
                ));

            let map = index_map(&config);
            let success_result = make_step_result(true, None);
            assert_eq!(
                Gateway::resolve_next_step(&config, 0, &success_result, &map),
                Some(1),
                "success=true should route to ok_path"
            );

            let failure_result = make_step_result(false, None);
            assert_eq!(
                Gateway::resolve_next_step(&config, 0, &failure_result, &map),
                Some(2),
                "success=false should route to err_path"
            );
        }

        #[test]
        fn branch_with_body_field_condition_evaluates_correctly() {
            let config = ChainConfig::new("body-branch")
                .with_step(
                    ChainStepConfig::new("api_call", "p", "t", serde_json::json!({}))
                        .with_branch(BranchCondition::new(
                            "body.result.code",
                            BranchOperator::Eq,
                            Some(serde_json::json!(200)),
                            "process",
                        ))
                        .with_branch(BranchCondition::new(
                            "body.result.code",
                            BranchOperator::Eq,
                            Some(serde_json::json!(404)),
                            "not_found",
                        ))
                        .with_default_next("error_handler"),
                )
                .with_step(ChainStepConfig::new(
                    "process",
                    "p",
                    "t",
                    serde_json::json!({}),
                ))
                .with_step(ChainStepConfig::new(
                    "not_found",
                    "p",
                    "t",
                    serde_json::json!({}),
                ))
                .with_step(ChainStepConfig::new(
                    "error_handler",
                    "p",
                    "t",
                    serde_json::json!({}),
                ));

            let map = index_map(&config);
            let result_200 = make_step_result(
                true,
                Some(serde_json::json!({"result": {"code": 200, "data": "ok"}})),
            );
            assert_eq!(
                Gateway::resolve_next_step(&config, 0, &result_200, &map),
                Some(1),
                "code 200 should route to process"
            );

            let result_404 =
                make_step_result(true, Some(serde_json::json!({"result": {"code": 404}})));
            assert_eq!(
                Gateway::resolve_next_step(&config, 0, &result_404, &map),
                Some(2),
                "code 404 should route to not_found"
            );

            let result_500 =
                make_step_result(true, Some(serde_json::json!({"result": {"code": 500}})));
            assert_eq!(
                Gateway::resolve_next_step(&config, 0, &result_500, &map),
                Some(3),
                "code 500 should fall through to default_next error_handler"
            );
        }

        #[test]
        fn branch_with_gt_operator_routes_to_correct_step() {
            let config = ChainConfig::new("gt-branch")
                .with_step(
                    ChainStepConfig::new("check_capacity", "p", "t", serde_json::json!({}))
                        .with_branch(BranchCondition::new(
                            "body.desired_capacity",
                            BranchOperator::Gt,
                            Some(serde_json::json!(10)),
                            "abort",
                        ))
                        .with_default_next("proceed"),
                )
                .with_step(ChainStepConfig::new(
                    "proceed",
                    "p",
                    "t",
                    serde_json::json!({}),
                ))
                .with_step(ChainStepConfig::new(
                    "abort",
                    "p",
                    "t",
                    serde_json::json!({}),
                ));

            let map = index_map(&config);

            // desired_capacity = 15 > 10 → branch to "abort" (index 2)
            let result_high =
                make_step_result(true, Some(serde_json::json!({"desired_capacity": 15})));
            assert_eq!(
                Gateway::resolve_next_step(&config, 0, &result_high, &map),
                Some(2),
                "desired_capacity 15 > 10 should route to abort"
            );

            // desired_capacity = 5 <= 10 → no match, default_next "proceed" (index 1)
            let result_low =
                make_step_result(true, Some(serde_json::json!({"desired_capacity": 5})));
            assert_eq!(
                Gateway::resolve_next_step(&config, 0, &result_low, &map),
                Some(1),
                "desired_capacity 5 <= 10 should fall through to proceed"
            );
        }
    }

    // -- Quota tests ----------------------------------------------------------

    fn make_quota_policy(
        namespace: &str,
        tenant: &str,
        max_actions: u64,
        window: acteon_core::QuotaWindow,
        overage_behavior: acteon_core::OverageBehavior,
        enabled: bool,
    ) -> acteon_core::QuotaPolicy {
        acteon_core::QuotaPolicy {
            id: uuid::Uuid::new_v4().to_string(),
            namespace: namespace.into(),
            tenant: tenant.into(),
            provider: None,
            principal: None,
            per_principal: false,
            max_actions,
            window,
            overage_behavior,
            enabled,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            description: None,
            labels: HashMap::new(),
        }
    }

    fn make_quota_policy_for_provider(
        namespace: &str,
        tenant: &str,
        provider: &str,
        max_actions: u64,
        window: acteon_core::QuotaWindow,
        overage_behavior: acteon_core::OverageBehavior,
        enabled: bool,
    ) -> acteon_core::QuotaPolicy {
        let mut p = make_quota_policy(
            namespace,
            tenant,
            max_actions,
            window,
            overage_behavior,
            enabled,
        );
        p.provider = Some(provider.into());
        p
    }

    fn make_quota_policy_for_principal(
        namespace: &str,
        tenant: &str,
        principal: &str,
        max_actions: u64,
        window: acteon_core::QuotaWindow,
        overage_behavior: acteon_core::OverageBehavior,
        enabled: bool,
    ) -> acteon_core::QuotaPolicy {
        let mut p = make_quota_policy(
            namespace,
            tenant,
            max_actions,
            window,
            overage_behavior,
            enabled,
        );
        p.principal = Some(principal.into());
        p
    }

    fn build_gateway_with_quota(
        policies: Vec<acteon_core::QuotaPolicy>,
    ) -> crate::gateway::Gateway {
        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());

        GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .rules(vec![])
            .provider(Arc::new(MockProvider::new("email")))
            .executor_config(ExecutorConfig {
                max_retries: 0,
                execution_timeout: Duration::from_secs(5),
                max_concurrent: 10,
                ..ExecutorConfig::default()
            })
            .quota_policies(policies)
            .build()
            .expect("gateway should build")
    }

    #[tokio::test]
    async fn caller_payload_markers_cannot_bypass_quota() {
        let policy = make_quota_policy(
            "notifications",
            "tenant-1",
            1,
            acteon_core::QuotaWindow::Hourly,
            acteon_core::OverageBehavior::Block,
            true,
        );
        let gw = build_gateway_with_quota(vec![policy]);
        assert!(matches!(
            gw.dispatch(test_action(), None).await.unwrap(),
            ActionOutcome::Executed(_)
        ));
        for marker in [
            "_scheduled_dispatch",
            "_recurring_dispatch",
            "_group_dispatch",
        ] {
            let mut action = test_action();
            action.payload = serde_json::json!({marker: true});
            assert!(
                matches!(
                    gw.dispatch(action, None).await.unwrap(),
                    ActionOutcome::QuotaExceeded { .. }
                ),
                "accepted {marker}"
            );
        }
        assert!(matches!(
            gw.dispatch_precounted_action(test_action()).await.unwrap(),
            ActionOutcome::Executed(_)
        ));
    }

    #[tokio::test]
    async fn quota_blocks_when_exceeded() {
        let policy = make_quota_policy(
            "notifications",
            "tenant-1",
            3,
            acteon_core::QuotaWindow::Hourly,
            acteon_core::OverageBehavior::Block,
            true,
        );
        let gw = build_gateway_with_quota(vec![policy]);

        // First 3 dispatches should succeed.
        for i in 0..3 {
            let outcome = gw.dispatch(test_action(), None).await.unwrap();
            assert!(
                matches!(outcome, ActionOutcome::Executed(_)),
                "dispatch {i} should succeed within quota"
            );
        }

        // 4th dispatch should be blocked.
        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        match outcome {
            ActionOutcome::QuotaExceeded {
                tenant,
                limit,
                used,
                overage_behavior,
            } => {
                assert_eq!(tenant, "tenant-1");
                assert_eq!(limit, 3);
                assert_eq!(used, 4, "post-increment value after atomic increment");
                assert_eq!(overage_behavior, "block");
            }
            other => panic!("expected QuotaExceeded, got {other:?}"),
        }

        let snap = gw.metrics().snapshot();
        assert_eq!(snap.executed, 3);
        assert_eq!(snap.quota_exceeded, 1);
    }

    #[tokio::test]
    async fn quota_warns_when_exceeded() {
        let policy = make_quota_policy(
            "notifications",
            "tenant-1",
            2,
            acteon_core::QuotaWindow::Hourly,
            acteon_core::OverageBehavior::Warn,
            true,
        );
        let gw = build_gateway_with_quota(vec![policy]);

        // Dispatch 3 actions — all should succeed because Warn doesn't block.
        for i in 0..3 {
            let outcome = gw.dispatch(test_action(), None).await.unwrap();
            assert!(
                matches!(outcome, ActionOutcome::Executed(_)),
                "dispatch {i} should succeed with Warn overage behavior"
            );
        }

        let snap = gw.metrics().snapshot();
        assert_eq!(snap.executed, 3);
        assert_eq!(
            snap.quota_warned, 1,
            "third dispatch should trigger a quota warning"
        );
        assert_eq!(
            snap.quota_exceeded, 0,
            "Warn behavior should not increment exceeded"
        );
    }

    #[tokio::test]
    async fn quota_allows_when_under_limit() {
        let policy = make_quota_policy(
            "notifications",
            "tenant-1",
            10,
            acteon_core::QuotaWindow::Hourly,
            acteon_core::OverageBehavior::Block,
            true,
        );
        let gw = build_gateway_with_quota(vec![policy]);

        // Dispatch 5 actions — all well under the limit of 10.
        for i in 0..5 {
            let outcome = gw.dispatch(test_action(), None).await.unwrap();
            assert!(
                matches!(outcome, ActionOutcome::Executed(_)),
                "dispatch {i} should succeed under quota limit"
            );
        }

        let snap = gw.metrics().snapshot();
        assert_eq!(snap.executed, 5);
        assert_eq!(snap.quota_exceeded, 0);
        assert_eq!(snap.quota_warned, 0);
    }

    #[tokio::test]
    async fn quota_ignores_disabled_policy() {
        let policy = make_quota_policy(
            "notifications",
            "tenant-1",
            2,
            acteon_core::QuotaWindow::Hourly,
            acteon_core::OverageBehavior::Block,
            false, // disabled
        );
        let gw = build_gateway_with_quota(vec![policy]);

        // Even though max_actions=2, the disabled policy should be ignored.
        for i in 0..5 {
            let outcome = gw.dispatch(test_action(), None).await.unwrap();
            assert!(
                matches!(outcome, ActionOutcome::Executed(_)),
                "dispatch {i} should succeed with disabled quota policy"
            );
        }

        let snap = gw.metrics().snapshot();
        assert_eq!(snap.executed, 5);
        assert_eq!(snap.quota_exceeded, 0);
    }

    #[tokio::test]
    async fn quota_independent_per_tenant() {
        let policy_a = make_quota_policy(
            "notifications",
            "tenant-a",
            2,
            acteon_core::QuotaWindow::Hourly,
            acteon_core::OverageBehavior::Block,
            true,
        );
        let policy_b = make_quota_policy(
            "notifications",
            "tenant-b",
            3,
            acteon_core::QuotaWindow::Hourly,
            acteon_core::OverageBehavior::Block,
            true,
        );
        let gw = build_gateway_with_quota(vec![policy_a, policy_b]);

        let action_a = || {
            Action::new(
                "notifications",
                "tenant-a",
                "email",
                "send_email",
                serde_json::json!({"to": "a@example.com"}),
            )
        };
        let action_b = || {
            Action::new(
                "notifications",
                "tenant-b",
                "email",
                "send_email",
                serde_json::json!({"to": "b@example.com"}),
            )
        };

        // Tenant A: 2 succeed, 3rd blocked.
        for _ in 0..2 {
            let outcome = gw.dispatch(action_a(), None).await.unwrap();
            assert!(matches!(outcome, ActionOutcome::Executed(_)));
        }
        let outcome_a3 = gw.dispatch(action_a(), None).await.unwrap();
        assert!(
            matches!(outcome_a3, ActionOutcome::QuotaExceeded { .. }),
            "tenant-a third dispatch should be blocked"
        );

        // Tenant B should still have quota remaining — 3 succeed, 4th blocked.
        for _ in 0..3 {
            let outcome = gw.dispatch(action_b(), None).await.unwrap();
            assert!(matches!(outcome, ActionOutcome::Executed(_)));
        }
        let outcome_b4 = gw.dispatch(action_b(), None).await.unwrap();
        assert!(
            matches!(outcome_b4, ActionOutcome::QuotaExceeded { .. }),
            "tenant-b fourth dispatch should be blocked"
        );

        let snap = gw.metrics().snapshot();
        assert_eq!(snap.executed, 5, "2 from tenant-a + 3 from tenant-b");
        assert_eq!(snap.quota_exceeded, 2, "one block per tenant");
    }

    #[tokio::test]
    async fn quota_degrades_when_exceeded() {
        let policy = make_quota_policy(
            "notifications",
            "tenant-1",
            2,
            acteon_core::QuotaWindow::Hourly,
            acteon_core::OverageBehavior::Degrade {
                fallback_provider: "sms-fallback".into(),
            },
            true,
        );
        // Need both providers registered so the gateway builds cleanly.
        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());
        let gw = GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .rules(vec![])
            .provider(Arc::new(MockProvider::new("email")))
            .provider(Arc::new(MockProvider::new("sms-fallback")))
            .executor_config(ExecutorConfig {
                max_retries: 0,
                execution_timeout: Duration::from_secs(5),
                max_concurrent: 10,
                ..ExecutorConfig::default()
            })
            .quota_policies(vec![policy])
            .build()
            .expect("gateway should build");

        // First 2 dispatches succeed normally on the primary provider.
        for i in 0..2 {
            let outcome = gw.dispatch(test_action(), None).await.unwrap();
            assert!(
                matches!(outcome, ActionOutcome::Executed(_)),
                "dispatch {i} should succeed within quota"
            );
        }

        // 3rd dispatch: the quota is exceeded on the primary
        // provider, but Degrade semantics re-route to the fallback
        // and actually execute there. The caller sees a regular
        // Executed outcome, not QuotaExceeded — the fix for the
        // pre-Phase-3 bug where degraded dispatches were silently
        // dropped.
        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(
            matches!(outcome, ActionOutcome::Executed(_)),
            "degrade should re-dispatch through the fallback provider, got {outcome:?}"
        );

        let snap = gw.metrics().snapshot();
        assert_eq!(
            snap.executed, 3,
            "2 on primary + 1 on fallback after degrade"
        );
        assert_eq!(snap.quota_degraded, 1, "one degrade event recorded");
        assert_eq!(
            snap.quota_exceeded, 0,
            "Degrade does not increment the exceeded counter"
        );
    }

    #[tokio::test]
    async fn invalid_or_blocked_quota_indexes_fail_closed_before_provider_execution() {
        for raw in [
            "{invalid}".to_owned(),
            serde_json::json!({"format": "acteon.quota-index.blocked.v1", "namespace": "notifications",
                "tenant": "tenant-1", "ids": []}).to_string(),
            serde_json::to_string(&vec!["policy"; acteon_core::MAX_POLICIES_PER_BUCKET + 1]).unwrap(),
        ] {
            let gw = build_gateway_with_quota(vec![]);
            gw.state_store().set(&acteon_state::quotas::index_key("notifications", "tenant-1"), &raw, None).await.unwrap();
            assert!(matches!(gw.dispatch(test_action(), None).await, Err(crate::GatewayError::Configuration(_))));
            assert_eq!(gw.metrics().snapshot().executed, 0);
        }
    }

    #[tokio::test]
    async fn cleanup_repairs_a_legacy_orphan_before_cold_quota_enforcement() {
        let policy = make_quota_policy(
            "notifications",
            "tenant-1",
            1,
            acteon_core::QuotaWindow::Hourly,
            acteon_core::OverageBehavior::Block,
            true,
        );
        let gw = Arc::new(build_gateway_with_quota(vec![]));
        gw.state_store()
            .set(
                &acteon_state::quotas::policy_key(&policy.id),
                &serde_json::to_string(&policy).unwrap(),
                None,
            )
            .await
            .unwrap();
        let (_, rx) = tokio::sync::mpsc::channel(1);
        let mut processor = crate::BackgroundProcessor::new(
            crate::BackgroundConfig::default(),
            gw.group_manager(),
            gw.state_store().clone(),
            gw.metrics_arc(),
            vec![],
            rx,
        )
        .with_gateway(gw.clone());
        processor.tick(crate::BackgroundJob::Cleanup).await.unwrap();
        assert!(matches!(
            gw.dispatch(test_action(), None).await.unwrap(),
            ActionOutcome::Executed(_)
        ));
        assert!(matches!(
            gw.dispatch(test_action(), None).await.unwrap(),
            ActionOutcome::QuotaExceeded { .. }
        ));
    }

    #[tokio::test]
    async fn quota_passes_through_when_no_policy() {
        // Build a gateway with no quota policies at all.
        let gw = build_gateway_with_quota(vec![]);

        // All dispatches should succeed — no quota enforcement.
        for i in 0..10 {
            let outcome = gw.dispatch(test_action(), None).await.unwrap();
            assert!(
                matches!(outcome, ActionOutcome::Executed(_)),
                "dispatch {i} should succeed with no quota policy"
            );
        }

        let snap = gw.metrics().snapshot();
        assert_eq!(snap.executed, 10);
        assert_eq!(snap.quota_exceeded, 0);
        assert_eq!(snap.quota_warned, 0);
        assert_eq!(snap.quota_degraded, 0);
    }

    #[tokio::test]
    async fn dry_run_skips_quota_check() {
        let policy = make_quota_policy(
            "notifications",
            "tenant-1",
            1,
            acteon_core::QuotaWindow::Hourly,
            acteon_core::OverageBehavior::Block,
            true,
        );
        let gw = build_gateway_with_quota(vec![policy]);

        // Use up the single allowed action.
        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(matches!(outcome, ActionOutcome::Executed(_)));

        // Normal dispatch should now be blocked.
        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(matches!(outcome, ActionOutcome::QuotaExceeded { .. }));

        // Dry-run should bypass quota and return DryRun verdict.
        let outcome = gw.dispatch_dry_run(test_action(), None).await.unwrap();
        assert!(
            matches!(outcome, ActionOutcome::DryRun { .. }),
            "dry-run should skip quota check and return DryRun, got {outcome:?}"
        );

        let snap = gw.metrics().snapshot();
        assert_eq!(
            snap.quota_exceeded, 1,
            "only the real dispatch should count"
        );
    }

    // -- Per-provider quota tests (Phase 3) ----------------------------------

    fn build_gateway_with_two_providers(
        policies: Vec<acteon_core::QuotaPolicy>,
    ) -> crate::gateway::Gateway {
        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());
        GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .rules(vec![])
            .provider(Arc::new(MockProvider::new("email")))
            .provider(Arc::new(MockProvider::new("slack")))
            .executor_config(ExecutorConfig {
                max_retries: 0,
                execution_timeout: Duration::from_secs(5),
                max_concurrent: 10,
                ..ExecutorConfig::default()
            })
            .quota_policies(policies)
            .build()
            .expect("gateway should build")
    }

    fn action_for_provider(provider: &str) -> Action {
        Action::new(
            "notifications",
            "tenant-1",
            provider,
            "send",
            serde_json::json!({"to": "user@example.com"}),
        )
    }

    #[tokio::test]
    async fn per_provider_quota_scopes_only_matching_provider() {
        // A slack-scoped policy should not count email dispatches.
        let slack_policy = make_quota_policy_for_provider(
            "notifications",
            "tenant-1",
            "slack",
            2,
            acteon_core::QuotaWindow::Hourly,
            acteon_core::OverageBehavior::Block,
            true,
        );
        let gw = build_gateway_with_two_providers(vec![slack_policy]);

        // 5 email dispatches — should NOT count against the slack policy.
        for _ in 0..5 {
            let outcome = gw
                .dispatch(action_for_provider("email"), None)
                .await
                .unwrap();
            assert!(
                matches!(outcome, ActionOutcome::Executed(_)),
                "email dispatches must ignore a slack-scoped policy"
            );
        }

        // 2 slack dispatches succeed (within slack cap).
        for _ in 0..2 {
            let outcome = gw
                .dispatch(action_for_provider("slack"), None)
                .await
                .unwrap();
            assert!(matches!(outcome, ActionOutcome::Executed(_)));
        }

        // 3rd slack dispatch is blocked.
        let outcome = gw
            .dispatch(action_for_provider("slack"), None)
            .await
            .unwrap();
        assert!(matches!(outcome, ActionOutcome::QuotaExceeded { .. }));

        let snap = gw.metrics().snapshot();
        assert_eq!(snap.executed, 7);
        assert_eq!(snap.quota_exceeded, 1);
    }

    #[tokio::test]
    async fn generic_and_provider_scoped_policies_stack() {
        // Generic tenant cap of 10, plus an 3/hour burst cap on slack.
        // Slack dispatches are enforced by both; other providers
        // only by the generic cap.
        let generic = make_quota_policy(
            "notifications",
            "tenant-1",
            10,
            acteon_core::QuotaWindow::Hourly,
            acteon_core::OverageBehavior::Block,
            true,
        );
        let slack_burst = make_quota_policy_for_provider(
            "notifications",
            "tenant-1",
            "slack",
            3,
            acteon_core::QuotaWindow::Hourly,
            acteon_core::OverageBehavior::Block,
            true,
        );
        let gw = build_gateway_with_two_providers(vec![generic, slack_burst]);

        // 3 slack dispatches ok (slack burst limit met, generic at 3/10).
        for _ in 0..3 {
            let outcome = gw
                .dispatch(action_for_provider("slack"), None)
                .await
                .unwrap();
            assert!(matches!(outcome, ActionOutcome::Executed(_)));
        }

        // 4th slack dispatch hits the slack burst cap — blocked.
        let outcome = gw
            .dispatch(action_for_provider("slack"), None)
            .await
            .unwrap();
        assert!(matches!(outcome, ActionOutcome::QuotaExceeded { .. }));

        // Blocked request should NOT have consumed any budget on the
        // generic cap (rollback semantics). Email can still dispatch
        // 7 more times before hitting the generic cap of 10.
        for _ in 0..7 {
            let outcome = gw
                .dispatch(action_for_provider("email"), None)
                .await
                .unwrap();
            assert!(
                matches!(outcome, ActionOutcome::Executed(_)),
                "generic cap should not include the blocked slack attempt"
            );
        }

        // 11th total dispatch across any provider — generic cap blocks.
        let outcome = gw
            .dispatch(action_for_provider("email"), None)
            .await
            .unwrap();
        assert!(
            matches!(outcome, ActionOutcome::QuotaExceeded { .. }),
            "generic cap should kick in after 3 slack + 7 email = 10 dispatches"
        );

        let snap = gw.metrics().snapshot();
        assert_eq!(snap.executed, 10);
        assert_eq!(snap.quota_exceeded, 2);
    }

    #[tokio::test]
    async fn blocked_dispatch_rolls_back_all_applicable_counters() {
        // When one policy blocks, every counter incremented during
        // the call must be rolled back so the blocked dispatch does
        // not consume any budget on the sibling policies.
        let generic = make_quota_policy(
            "notifications",
            "tenant-1",
            100,
            acteon_core::QuotaWindow::Hourly,
            acteon_core::OverageBehavior::Warn,
            true,
        );
        let slack = make_quota_policy_for_provider(
            "notifications",
            "tenant-1",
            "slack",
            1,
            acteon_core::QuotaWindow::Hourly,
            acteon_core::OverageBehavior::Block,
            true,
        );
        let gw = build_gateway_with_two_providers(vec![generic, slack]);

        // First slack dispatch succeeds.
        let outcome = gw
            .dispatch(action_for_provider("slack"), None)
            .await
            .unwrap();
        assert!(matches!(outcome, ActionOutcome::Executed(_)));

        // Second slack dispatch hits the slack block — should roll
        // back both the slack counter (no effect, since block fires)
        // AND the generic counter. After this, 99 email dispatches
        // should still fit under the generic cap of 100.
        let outcome = gw
            .dispatch(action_for_provider("slack"), None)
            .await
            .unwrap();
        assert!(matches!(outcome, ActionOutcome::QuotaExceeded { .. }));

        for _ in 0..99 {
            let outcome = gw
                .dispatch(action_for_provider("email"), None)
                .await
                .unwrap();
            assert!(matches!(outcome, ActionOutcome::Executed(_)));
        }

        let snap = gw.metrics().snapshot();
        // 1 slack + 99 email = 100 executed.
        assert_eq!(snap.executed, 100);
        assert_eq!(snap.quota_exceeded, 1, "slack block");
    }

    #[tokio::test]
    async fn degrade_fallback_still_enforces_fallback_provider_quota() {
        // Primary has a degrade-to-fallback policy. The fallback
        // provider ALSO has its own per-provider block policy.
        // Without the fallback re-check, a degraded dispatch
        // would silently bypass the fallback's rate limit; this
        // test proves it does not.
        let primary_degrade = make_quota_policy_for_provider(
            "notifications",
            "tenant-1",
            "email",
            1,
            acteon_core::QuotaWindow::Hourly,
            acteon_core::OverageBehavior::Degrade {
                fallback_provider: "slack".into(),
            },
            true,
        );
        let fallback_block = make_quota_policy_for_provider(
            "notifications",
            "tenant-1",
            "slack",
            1,
            acteon_core::QuotaWindow::Hourly,
            acteon_core::OverageBehavior::Block,
            true,
        );
        let gw = build_gateway_with_two_providers(vec![primary_degrade, fallback_block]);

        // 1st email dispatch: within primary cap, executes on email.
        let outcome = gw
            .dispatch(action_for_provider("email"), None)
            .await
            .unwrap();
        assert!(matches!(outcome, ActionOutcome::Executed(_)));

        // 2nd email dispatch: exceeds primary → degrades to slack.
        // Slack cap is 1 and has not been used, so it executes on slack.
        let outcome = gw
            .dispatch(action_for_provider("email"), None)
            .await
            .unwrap();
        assert!(
            matches!(outcome, ActionOutcome::Executed(_)),
            "first degrade should succeed on fallback"
        );

        // 3rd email dispatch: exceeds primary → degrades to slack,
        // but slack cap is now also exhausted → block wins.
        let outcome = gw
            .dispatch(action_for_provider("email"), None)
            .await
            .unwrap();
        match outcome {
            ActionOutcome::QuotaExceeded {
                overage_behavior, ..
            } => {
                assert_eq!(
                    overage_behavior, "block",
                    "fallback provider's block policy must apply"
                );
            }
            other => panic!("expected the fallback's block policy to fire, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn strictest_policy_wins_block_over_warn() {
        // Generic warn cap and slack block cap. When a slack dispatch
        // exceeds both, the block outcome must win over warn.
        let generic = make_quota_policy(
            "notifications",
            "tenant-1",
            1,
            acteon_core::QuotaWindow::Hourly,
            acteon_core::OverageBehavior::Warn,
            true,
        );
        let slack_block = make_quota_policy_for_provider(
            "notifications",
            "tenant-1",
            "slack",
            1,
            acteon_core::QuotaWindow::Hourly,
            acteon_core::OverageBehavior::Block,
            true,
        );
        let gw = build_gateway_with_two_providers(vec![generic, slack_block]);

        // First slack dispatch succeeds.
        let _ = gw
            .dispatch(action_for_provider("slack"), None)
            .await
            .unwrap();

        // Second slack dispatch exceeds both policies — block wins.
        let outcome = gw
            .dispatch(action_for_provider("slack"), None)
            .await
            .unwrap();
        match outcome {
            ActionOutcome::QuotaExceeded {
                overage_behavior, ..
            } => {
                assert_eq!(overage_behavior, "block");
            }
            other => panic!("expected QuotaExceeded (block), got {other:?}"),
        }
    }

    // -- Provider metrics integration test -----------------------------------

    /// Provider that succeeds after a delay.
    struct SlowProvider {
        name: String,
        delay_ms: u64,
    }

    impl SlowProvider {
        fn new(name: &str, delay_ms: u64) -> Self {
            Self {
                name: name.to_owned(),
                delay_ms,
            }
        }
    }

    #[async_trait]
    impl DynProvider for SlowProvider {
        fn name(&self) -> &str {
            &self.name
        }

        async fn execute(&self, _action: &Action) -> Result<ProviderResponse, ProviderError> {
            tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
            Ok(ProviderResponse::success(serde_json::json!({"ok": true})))
        }

        async fn health_check(&self) -> Result<(), ProviderError> {
            Ok(())
        }
    }

    /// Provider that always fails.
    struct FailingProvider {
        name: String,
    }

    impl FailingProvider {
        fn new(name: &str) -> Self {
            Self {
                name: name.to_owned(),
            }
        }
    }

    #[async_trait]
    impl DynProvider for FailingProvider {
        fn name(&self) -> &str {
            &self.name
        }

        async fn execute(&self, _action: &Action) -> Result<ProviderResponse, ProviderError> {
            Err(ProviderError::ExecutionFailed("intentional failure".into()))
        }

        async fn health_check(&self) -> Result<(), ProviderError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn provider_metrics_recorded_on_dispatch() {
        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());

        let gw = GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .provider(Arc::new(SlowProvider::new("email", 50)))
            .provider(Arc::new(FailingProvider::new("sms")))
            .executor_config(ExecutorConfig {
                max_retries: 0,
                execution_timeout: Duration::from_secs(5),
                max_concurrent: 10,
                ..ExecutorConfig::default()
            })
            .build()
            .expect("gateway should build");

        // Dispatch successful action to email provider
        let action1 = Action::new(
            "notifications",
            "tenant-1",
            "email",
            "send_email",
            serde_json::json!({"to": "user@example.com"}),
        );
        let outcome1 = gw.dispatch(action1, None).await.unwrap();
        assert!(matches!(outcome1, ActionOutcome::Executed(_)));

        // Dispatch another successful action
        let action2 = Action::new(
            "notifications",
            "tenant-1",
            "email",
            "send_email",
            serde_json::json!({"to": "admin@example.com"}),
        );
        let outcome2 = gw.dispatch(action2, None).await.unwrap();
        assert!(matches!(outcome2, ActionOutcome::Executed(_)));

        // Dispatch failing action to sms provider
        let action3 = Action::new(
            "notifications",
            "tenant-1",
            "sms",
            "send_sms",
            serde_json::json!({"to": "+1234567890"}),
        );
        let outcome3 = gw.dispatch(action3, None).await.unwrap();
        assert!(matches!(outcome3, ActionOutcome::Failed { .. }));

        // Check provider metrics
        let provider_stats = gw.provider_metrics().snapshot();

        // Email provider should have 2 successes
        let email_stats = provider_stats
            .get("email")
            .expect("email provider should exist");
        assert_eq!(email_stats.total_requests, 2);
        assert_eq!(email_stats.successes, 2);
        assert_eq!(email_stats.failures, 0);
        assert!((email_stats.success_rate - 100.0).abs() < f64::EPSILON);
        assert!(
            email_stats.avg_latency_ms > 0.0,
            "should have recorded latency"
        );
        assert!(email_stats.p50_latency_ms > 0.0, "p50 should be computed");
        assert!(
            email_stats.last_request_at.is_some(),
            "should have timestamp"
        );
        assert!(email_stats.last_error.is_none(), "no errors recorded");

        // SMS provider should have 1 failure
        let sms_stats = provider_stats
            .get("sms")
            .expect("sms provider should exist");
        assert_eq!(sms_stats.total_requests, 1);
        assert_eq!(sms_stats.successes, 0);
        assert_eq!(sms_stats.failures, 1);
        assert!((sms_stats.success_rate - 0.0).abs() < f64::EPSILON);
        assert!(sms_stats.last_error.is_some(), "should have error message");
        assert!(
            sms_stats
                .last_error
                .as_ref()
                .unwrap()
                .contains("intentional failure")
        );

        // Gateway metrics should also reflect executions
        let gateway_snap = gw.metrics().snapshot();
        assert_eq!(gateway_snap.dispatched, 3);
        assert_eq!(gateway_snap.executed, 2);
        assert_eq!(gateway_snap.failed, 1);
    }

    #[tokio::test]
    async fn provider_metrics_records_rerouted_provider() {
        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());

        let rules = vec![Rule::new(
            "reroute-to-sms",
            Expr::Bool(true),
            RuleAction::Reroute {
                target_provider: "sms-fallback".into(),
            },
        )];

        let gw = GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .rules(rules)
            .provider(Arc::new(MockProvider::new("email")))
            .provider(Arc::new(MockProvider::new("sms-fallback")))
            .executor_config(ExecutorConfig {
                max_retries: 0,
                execution_timeout: Duration::from_secs(5),
                max_concurrent: 10,
                ..ExecutorConfig::default()
            })
            .build()
            .expect("gateway should build");

        // Dispatch action that will be rerouted
        let action = Action::new(
            "notifications",
            "tenant-1",
            "email",
            "send_email",
            serde_json::json!({"to": "user@example.com"}),
        );
        let outcome = gw.dispatch(action, None).await.unwrap();
        assert!(matches!(outcome, ActionOutcome::Rerouted { .. }));

        // Provider metrics should record stats for the rerouted provider (sms-fallback), not email
        let provider_stats = gw.provider_metrics().snapshot();

        // Email provider should have no stats (action was rerouted before execution)
        assert!(
            provider_stats.get("email").is_none(),
            "email provider should not have executed"
        );

        // SMS fallback provider should have stats
        let sms_stats = provider_stats
            .get("sms-fallback")
            .expect("sms-fallback should exist");
        assert_eq!(sms_stats.total_requests, 1);
        assert_eq!(sms_stats.successes, 1);
    }

    #[tokio::test]
    async fn provider_metrics_multiple_providers_concurrent() {
        let store = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());

        let gw = GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .provider(Arc::new(MockProvider::new("email")))
            .provider(Arc::new(MockProvider::new("slack")))
            .provider(Arc::new(MockProvider::new("pagerduty")))
            .executor_config(ExecutorConfig {
                max_retries: 0,
                execution_timeout: Duration::from_secs(5),
                max_concurrent: 50,
                ..ExecutorConfig::default()
            })
            .build()
            .expect("gateway should build");

        // Dispatch actions concurrently to different providers
        let gw = Arc::new(gw);
        let mut handles = Vec::new();

        for i in 0..30 {
            let gw_clone = Arc::clone(&gw);
            let handle = tokio::spawn(async move {
                let provider = match i % 3 {
                    0 => "email",
                    1 => "slack",
                    _ => "pagerduty",
                };
                let action = Action::new(
                    "notifications",
                    "tenant-1",
                    provider,
                    "send_notification",
                    serde_json::json!({"id": i}),
                );
                gw_clone.dispatch(action, None).await
            });
            handles.push(handle);
        }

        // Wait for all dispatches to complete
        for handle in handles {
            let outcome = handle.await.expect("task should complete").unwrap();
            assert!(matches!(outcome, ActionOutcome::Executed(_)));
        }

        // Check that all three providers have stats recorded
        let provider_stats = gw.provider_metrics().snapshot();
        assert_eq!(provider_stats.len(), 3, "should have stats for 3 providers");

        for provider in ["email", "slack", "pagerduty"] {
            let stats = provider_stats.get(provider).expect("provider should exist");
            assert_eq!(
                stats.total_requests, 10,
                "each provider should have 10 requests"
            );
            assert_eq!(stats.successes, 10);
            assert_eq!(stats.failures, 0);
        }

        // Gateway metrics
        let gateway_snap = gw.metrics().snapshot();
        assert_eq!(gateway_snap.dispatched, 30);
        assert_eq!(gateway_snap.executed, 30);
    }

    #[test]
    fn templates_for_scope_is_o1() {
        let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());

        let tpl_a = acteon_core::Template {
            id: "t1".into(),
            name: "welcome".into(),
            namespace: "ns1".into(),
            tenant: "t1".into(),
            content: "Hello {{ name }}".into(),
            description: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            labels: HashMap::new(),
        };
        let tpl_b = acteon_core::Template {
            id: "t2".into(),
            name: "farewell".into(),
            namespace: "ns1".into(),
            tenant: "t1".into(),
            content: "Bye {{ name }}".into(),
            description: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            labels: HashMap::new(),
        };
        let tpl_other = acteon_core::Template {
            id: "t3".into(),
            name: "other".into(),
            namespace: "ns2".into(),
            tenant: "t2".into(),
            content: "Other".into(),
            description: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            labels: HashMap::new(),
        };

        let gw = GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .template(tpl_a)
            .template(tpl_b)
            .template(tpl_other)
            .build()
            .unwrap();

        let scope1 = gw.templates_for_scope("ns1", "t1");
        assert_eq!(scope1.len(), 2);
        assert!(scope1.contains_key("welcome"));
        assert!(scope1.contains_key("farewell"));

        let scope2 = gw.templates_for_scope("ns2", "t2");
        assert_eq!(scope2.len(), 1);
        assert!(scope2.contains_key("other"));

        let empty = gw.templates_for_scope("ns3", "t3");
        assert!(empty.is_empty());
    }

    #[test]
    fn template_exists_check() {
        let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());

        let tpl = acteon_core::Template {
            id: "t1".into(),
            name: "welcome".into(),
            namespace: "ns".into(),
            tenant: "t".into(),
            content: "Hello".into(),
            description: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            labels: HashMap::new(),
        };

        let gw = GatewayBuilder::new()
            .state(store)
            .lock(lock)
            .template(tpl)
            .build()
            .unwrap();

        assert!(gw.template_exists("ns", "t", "welcome"));
        assert!(!gw.template_exists("ns", "t", "nonexistent"));
        assert!(!gw.template_exists("other", "t", "welcome"));
    }

    #[tokio::test]
    async fn sync_templates_from_store_round_trip() {
        let store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::new());
        let lock = Arc::new(MemoryDistributedLock::new());

        // Build a gateway with no templates.
        let gw = GatewayBuilder::new()
            .state(Arc::clone(&store))
            .lock(lock)
            .build()
            .unwrap();

        assert!(gw.templates_for_scope("ns", "t").is_empty());

        // Write a template to the state store (simulating another node's API write).
        let tpl = acteon_core::Template {
            id: "t1".into(),
            name: "synced".into(),
            namespace: "ns".into(),
            tenant: "t".into(),
            content: "{{ greeting }}".into(),
            description: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            labels: HashMap::new(),
        };
        let key = acteon_state::StateKey::new(
            "_system",
            "_templates",
            acteon_state::KeyKind::Template,
            "t1",
        );
        let data = serde_json::to_string(&tpl).unwrap();
        store.set(&key, &data, None).await.unwrap();

        // Sync and verify.
        let count = gw.sync_templates_from_store().await.unwrap();
        assert_eq!(count, 1);
        assert!(gw.template_exists("ns", "t", "synced"));
    }

    // -- Per-principal quota tests ------------------------------------------

    fn make_caller(id: &str) -> acteon_core::Caller {
        acteon_core::Caller {
            id: id.to_string(),
            principal: None,
            auth_method: "api_key".to_string(),
        }
    }

    #[tokio::test]
    async fn quota_principal_isolates_callers() {
        // Two principal-scoped policies (alice and bob), each
        // capped at 2. Alice exhausting her budget must not affect
        // bob, and dispatches with no caller never charge either.
        let alice = make_quota_policy_for_principal(
            "notifications",
            "tenant-1",
            "alice",
            2,
            acteon_core::QuotaWindow::Hourly,
            acteon_core::OverageBehavior::Block,
            true,
        );
        let bob = make_quota_policy_for_principal(
            "notifications",
            "tenant-1",
            "bob",
            2,
            acteon_core::QuotaWindow::Hourly,
            acteon_core::OverageBehavior::Block,
            true,
        );
        let gw = build_gateway_with_quota(vec![alice, bob]);

        let alice_caller = make_caller("alice");
        let bob_caller = make_caller("bob");

        // Alice burns through her cap.
        for _ in 0..2 {
            let outcome = gw
                .dispatch(test_action(), Some(&alice_caller))
                .await
                .unwrap();
            assert!(matches!(outcome, ActionOutcome::Executed(_)));
        }
        let blocked = gw
            .dispatch(test_action(), Some(&alice_caller))
            .await
            .unwrap();
        assert!(matches!(blocked, ActionOutcome::QuotaExceeded { .. }));

        // Bob still has his full budget.
        for _ in 0..2 {
            let outcome = gw.dispatch(test_action(), Some(&bob_caller)).await.unwrap();
            assert!(
                matches!(outcome, ActionOutcome::Executed(_)),
                "bob's bucket must be independent of alice's"
            );
        }
        // Unauthenticated dispatches never match a principal-scoped
        // policy, so they sail past both Alice's exhausted bucket
        // and Bob's.
        for _ in 0..5 {
            let outcome = gw.dispatch(test_action(), None).await.unwrap();
            assert!(matches!(outcome, ActionOutcome::Executed(_)));
        }
    }

    #[tokio::test]
    async fn quota_dynamic_per_principal_isolates_callers() {
        // A single policy with `per_principal: true`. It matches
        // any authenticated caller and maintains separate buckets.
        let mut policy = make_quota_policy(
            "notifications",
            "tenant-1",
            2,
            acteon_core::QuotaWindow::Hourly,
            acteon_core::OverageBehavior::Block,
            true,
        );
        policy.per_principal = true;
        let gw = build_gateway_with_quota(vec![policy]);

        let alice = make_caller("alice");
        let bob = make_caller("bob");

        // Alice burns her 2 slots.
        for _ in 0..2 {
            let res = gw.dispatch(test_action(), Some(&alice)).await.unwrap();
            assert!(matches!(res, ActionOutcome::Executed(_)));
        }
        let blocked = gw.dispatch(test_action(), Some(&alice)).await.unwrap();
        assert!(matches!(blocked, ActionOutcome::QuotaExceeded { .. }));

        // Bob still has his 2 slots (isolated from Alice even though
        // they share the same policy record).
        for _ in 0..2 {
            let res = gw.dispatch(test_action(), Some(&bob)).await.unwrap();
            assert!(matches!(res, ActionOutcome::Executed(_)));
        }
        let blocked_bob = gw.dispatch(test_action(), Some(&bob)).await.unwrap();
        assert!(matches!(blocked_bob, ActionOutcome::QuotaExceeded { .. }));

        // Anonymous dispatches don't match this policy at all, so they
        // are not capped by it.
        for _ in 0..10 {
            let res = gw.dispatch(test_action(), None).await.unwrap();
            assert!(matches!(res, ActionOutcome::Executed(_)));
        }
    }

    #[tokio::test]
    async fn quota_principal_layers_on_top_of_tenant_cap() {
        // A tenant-wide cap of 10 plus a per-principal cap of 2
        // for alice. Alice gets blocked at 2 even though the
        // tenant cap is far from exhausted; bob can keep going
        // until the tenant cap hits.
        let tenant_cap = make_quota_policy(
            "notifications",
            "tenant-1",
            10,
            acteon_core::QuotaWindow::Hourly,
            acteon_core::OverageBehavior::Block,
            true,
        );
        let alice_cap = make_quota_policy_for_principal(
            "notifications",
            "tenant-1",
            "alice",
            2,
            acteon_core::QuotaWindow::Hourly,
            acteon_core::OverageBehavior::Block,
            true,
        );
        let gw = build_gateway_with_quota(vec![tenant_cap, alice_cap]);

        let alice = make_caller("alice");
        let bob = make_caller("bob");

        // Alice: 2 succeed, 3rd blocked by her per-principal cap.
        for _ in 0..2 {
            let outcome = gw.dispatch(test_action(), Some(&alice)).await.unwrap();
            assert!(matches!(outcome, ActionOutcome::Executed(_)));
        }
        let blocked = gw.dispatch(test_action(), Some(&alice)).await.unwrap();
        assert!(
            matches!(blocked, ActionOutcome::QuotaExceeded { .. }),
            "alice should be blocked by her own per-principal cap before the tenant cap"
        );

        // Bob can fill the rest of the tenant budget (2 already
        // consumed by alice, so 8 more dispatches fit).
        for _ in 0..8 {
            let outcome = gw.dispatch(test_action(), Some(&bob)).await.unwrap();
            assert!(matches!(outcome, ActionOutcome::Executed(_)));
        }
        let tenant_blocked = gw.dispatch(test_action(), Some(&bob)).await.unwrap();
        assert!(
            matches!(tenant_blocked, ActionOutcome::QuotaExceeded { .. }),
            "11th dispatch should trip the tenant-wide cap"
        );
    }

    // -- Compliance two-phase (intent) audit ----------------------------------

    /// Audit store for compliance tests: collects every record, or fails
    /// every write when `fail` is set.
    struct TestAudit {
        fail: bool,
        records: Arc<Mutex<Vec<acteon_audit::AuditRecord>>>,
    }

    #[async_trait]
    impl acteon_audit::AuditStore for TestAudit {
        async fn record(
            &self,
            entry: acteon_audit::AuditRecord,
        ) -> Result<(), acteon_audit::AuditError> {
            if self.fail {
                return Err(acteon_audit::AuditError::Storage(
                    "synthetic failure".into(),
                ));
            }
            self.records.lock().unwrap().push(entry);
            Ok(())
        }
        async fn get_by_action_id(
            &self,
            _: &str,
        ) -> Result<Option<acteon_audit::AuditRecord>, acteon_audit::AuditError> {
            Ok(None)
        }
        async fn get_by_id(
            &self,
            _: &str,
        ) -> Result<Option<acteon_audit::AuditRecord>, acteon_audit::AuditError> {
            Ok(None)
        }
        async fn query(
            &self,
            _: &acteon_audit::AuditQuery,
        ) -> Result<acteon_audit::AuditPage, acteon_audit::AuditError> {
            Ok(acteon_audit::AuditPage {
                records: Vec::new(),
                total: Some(0),
                limit: 0,
                offset: 0,
                next_cursor: None,
            })
        }
        async fn cleanup_expired(&self) -> Result<u64, acteon_audit::AuditError> {
            Ok(0)
        }
    }

    /// Build a gateway with a `CapturingProvider` (so we can assert whether
    /// the provider was actually invoked), the given audit store, and an
    /// optional compliance config. Returns the gateway and the provider's
    /// captured-payloads handle.
    fn build_compliance_gateway(
        audit: Arc<dyn acteon_audit::AuditStore>,
        compliance: Option<acteon_core::ComplianceConfig>,
    ) -> (crate::gateway::Gateway, Arc<Mutex<Vec<serde_json::Value>>>) {
        let (provider, captured) = CapturingProvider::new("email");
        let mut builder = GatewayBuilder::new()
            .state(Arc::new(MemoryStateStore::new()))
            .lock(Arc::new(MemoryDistributedLock::new()))
            .rules(vec![])
            .provider(Arc::new(provider))
            .audit(audit)
            .executor_config(ExecutorConfig {
                max_retries: 0,
                execution_timeout: Duration::from_secs(5),
                max_concurrent: 10,
                ..ExecutorConfig::default()
            });
        if let Some(c) = compliance {
            builder = builder.compliance_config(c);
        }
        (builder.build().expect("gateway should build"), captured)
    }

    #[tokio::test]
    async fn compliance_intent_write_failure_aborts_before_execution() {
        // The whole point: in compliance mode, if the pre-execution intent
        // record can't be persisted, the dispatch fails closed BEFORE the
        // provider runs — no side effect, so nothing unaudited or duplicated.
        let records = Arc::new(Mutex::new(Vec::new()));
        let (gw, captured) = build_compliance_gateway(
            Arc::new(TestAudit {
                fail: true,
                records,
            }),
            Some(acteon_core::ComplianceConfig::new(
                acteon_core::ComplianceMode::Soc2,
            )),
        );
        let err = gw
            .dispatch(test_action(), None)
            .await
            .expect_err("intent audit failure must fail dispatch closed");
        assert!(
            matches!(err, crate::error::GatewayError::AuditWriteFailed(_)),
            "expected AuditWriteFailed, got {err:?}",
        );
        assert!(
            captured.lock().unwrap().is_empty(),
            "provider must NOT be invoked when the intent audit write fails",
        );
    }

    #[tokio::test]
    async fn compliance_happy_path_writes_intent_then_outcome() {
        // Healthy audit in compliance mode: the provider runs and BOTH a
        // pending intent record and the outcome record are persisted.
        let records = Arc::new(Mutex::new(Vec::new()));
        let (gw, captured) = build_compliance_gateway(
            Arc::new(TestAudit {
                fail: false,
                records: Arc::clone(&records),
            }),
            Some(acteon_core::ComplianceConfig::new(
                acteon_core::ComplianceMode::Soc2,
            )),
        );
        let outcome = gw.dispatch(test_action(), None).await.unwrap();
        assert!(matches!(outcome, ActionOutcome::Executed(_)));
        assert_eq!(captured.lock().unwrap().len(), 1, "provider invoked once");
        let recs = records.lock().unwrap();
        assert_eq!(recs.len(), 2, "one intent + one outcome record");
        assert_eq!(recs[0].outcome, "pending", "first record is the intent");
        assert_ne!(recs[1].outcome, "pending", "second record is the outcome");
        // Both records share the action id; the intent id is derived from it.
        assert_eq!(recs[0].action_id, recs[1].action_id);
    }

    #[tokio::test]
    async fn non_compliance_audit_failure_does_not_fail_dispatch() {
        // Without compliance there is no intent record and audit writes are
        // fire-and-forget — a failing store must NOT fail the dispatch, and
        // the provider still runs (unchanged behavior).
        let records = Arc::new(Mutex::new(Vec::new()));
        let (gw, captured) = build_compliance_gateway(
            Arc::new(TestAudit {
                fail: true,
                records,
            }),
            None,
        );
        let outcome = gw.dispatch(test_action(), None).await;
        assert!(
            outcome.is_ok(),
            "fire-and-forget audit must not fail dispatch: {outcome:?}",
        );
        assert_eq!(
            captured.lock().unwrap().len(),
            1,
            "provider runs normally without compliance",
        );
    }

    // -- advance_chain bounds check (definition shrunk mid-flight) ------------

    #[test]
    fn resolve_next_step_out_of_bounds_is_none_not_panic() {
        use acteon_core::{ChainConfig, ChainStepConfig, StepResult};
        use chrono::Utc;

        let config = ChainConfig::new("c").with_step(ChainStepConfig::new(
            "s0",
            "email",
            "send",
            serde_json::json!({}),
        ));
        let result = StepResult::new("s0", true, None, None, Utc::now());
        // A step index past the (1-step) definition must yield None, never panic.
        let next = crate::gateway::Gateway::resolve_next_step(&config, 5, &result, &HashMap::new());
        assert_eq!(next, None);
    }

    #[tokio::test]
    async fn advance_chain_fails_closed_when_definition_shrinks() {
        use acteon_core::{ChainConfig, ChainState, ChainStatus, ChainStepConfig};
        use acteon_state::{KeyKind, StateKey};
        use chrono::Utc;

        let gw = build_gateway(vec![]);
        let step = |n: &str| ChainStepConfig::new(n, "email", "send_email", serde_json::json!({}));

        // Register a 2-step definition, then seed a chain mid-flight at step 1.
        gw.set_chain_config(
            ChainConfig::new("shrink-test")
                .with_step(step("s0"))
                .with_step(step("s1")),
        )
        .expect("2-step config is valid");

        let now = Utc::now();
        let chain_state = ChainState {
            state_version: None,
            history_retention: None,
            chain_id: "c1".into(),
            chain_name: "shrink-test".into(),
            origin_action: test_action(),
            current_step: 1,
            total_steps: 2,
            status: ChainStatus::Running,
            terminal_outcome: None,
            step_results: vec![None, None],
            started_at: now,
            updated_at: now,
            expires_at: None,
            namespace: "notifications".into(),
            tenant: "tenant-1".into(),
            cancel_reason: None,
            cancelled_by: None,
            cancellation_handoff: None,
            execution_path: Vec::new(),
            parent_chain_id: None,
            parent_step_index: None,
            child_chain_ids: Vec::new(),
            task_id: None,
            parallel_state: None,
            parallel_sub_results: HashMap::new(),
            step_attempts: Vec::new(),
            step_history: Vec::new(),
            caller: None,
            chain_version: 1,
            config_snapshot: None,
            dispatch_receipt_id: None,
            search_attributes: Default::default(),
            wait_state: None,
        };
        let key = StateKey::new("notifications", "tenant-1", KeyKind::Chain, "c1");
        gw.state_store()
            .set(&key, &serde_json::to_string(&chain_state).unwrap(), None)
            .await
            .unwrap();

        // Now SHRINK the definition to 1 step, so the persisted current_step
        // (1) indexes the new config out of bounds.
        gw.set_chain_config(ChainConfig::new("shrink-test").with_step(step("s0")))
            .expect("1-step config is valid");

        // Must NOT panic — the chain settles as Failed instead.
        gw.advance_chain("notifications", "tenant-1", "c1")
            .await
            .expect("advance_chain handles the shrunk definition gracefully");

        let raw = gw.state_store().get(&key).await.unwrap().unwrap();
        let reloaded: ChainState = serde_json::from_str(&raw).unwrap();
        assert_eq!(
            reloaded.status,
            ChainStatus::Failed,
            "chain must fail closed when its definition shrank below current_step",
        );
    }

    #[tokio::test]
    async fn advance_chain_fails_closed_when_definition_grows() {
        use acteon_core::{ChainConfig, ChainState, ChainStatus, ChainStepConfig};
        use acteon_state::{KeyKind, StateKey};
        use chrono::Utc;

        let gw = build_gateway(vec![]);
        let step = |n: &str| ChainStepConfig::new(n, "email", "send_email", serde_json::json!({}));

        // A 2-step chain that has run past its original last step: current_step
        // is 2, and the per-step vectors are sized to the original 2.
        gw.set_chain_config(
            ChainConfig::new("grow-test")
                .with_step(step("s0"))
                .with_step(step("s1")),
        )
        .expect("2-step config is valid");

        let now = Utc::now();
        let chain_state = ChainState {
            state_version: None,
            history_retention: None,
            chain_id: "g1".into(),
            chain_name: "grow-test".into(),
            origin_action: test_action(),
            current_step: 2,
            total_steps: 2,
            status: ChainStatus::Running,
            terminal_outcome: None,
            step_results: vec![None, None],
            started_at: now,
            updated_at: now,
            expires_at: None,
            namespace: "notifications".into(),
            tenant: "tenant-1".into(),
            cancel_reason: None,
            cancelled_by: None,
            cancellation_handoff: None,
            execution_path: Vec::new(),
            parent_chain_id: None,
            parent_step_index: None,
            child_chain_ids: Vec::new(),
            task_id: None,
            parallel_state: None,
            parallel_sub_results: HashMap::new(),
            step_attempts: vec![0, 0],
            step_history: vec![Vec::new(), Vec::new()],
            caller: None,
            chain_version: 1,
            config_snapshot: None,
            dispatch_receipt_id: None,
            search_attributes: Default::default(),
            wait_state: None,
        };
        let key = StateKey::new("notifications", "tenant-1", KeyKind::Chain, "g1");
        gw.state_store()
            .set(&key, &serde_json::to_string(&chain_state).unwrap(), None)
            .await
            .unwrap();

        // GROW the definition to 4 steps. current_step (2) is now < config len
        // (4) — so it passes the shrink guard — but >= step_results.len() (2):
        // indexing step_results[2] would panic. It must fail closed instead.
        gw.set_chain_config(
            ChainConfig::new("grow-test")
                .with_step(step("s0"))
                .with_step(step("s1"))
                .with_step(step("s2"))
                .with_step(step("s3")),
        )
        .expect("4-step config is valid");

        gw.advance_chain("notifications", "tenant-1", "g1")
            .await
            .expect("advance_chain handles the grown definition without panicking");

        let raw = gw.state_store().get(&key).await.unwrap().unwrap();
        let reloaded: ChainState = serde_json::from_str(&raw).unwrap();
        assert_eq!(
            reloaded.status,
            ChainStatus::Failed,
            "chain must fail closed when its definition grew beyond its per-step vectors",
        );
    }

    #[tokio::test]
    async fn build_chain_dag_tolerates_grown_definition() {
        use acteon_core::{ChainConfig, ChainState, ChainStatus, ChainStepConfig};
        use chrono::Utc;

        // The public GET /v1/chains/{id}/dag endpoint reaches build_chain_dag,
        // which iterates the (possibly grown) config while indexing the chain's
        // original-sized step_results. A grown definition must not panic it.
        let gw = build_gateway(vec![]);
        let step = |n: &str| ChainStepConfig::new(n, "email", "send_email", serde_json::json!({}));
        gw.set_chain_config(
            ChainConfig::new("dag-grow")
                .with_step(step("s0"))
                .with_step(step("s1"))
                .with_step(step("s2")),
        )
        .expect("3-step config is valid");

        let now = Utc::now();
        let chain_state = ChainState {
            state_version: None,
            history_retention: None,
            chain_id: "d1".into(),
            chain_name: "dag-grow".into(),
            origin_action: test_action(),
            current_step: 0,
            total_steps: 1,
            status: ChainStatus::Running,
            terminal_outcome: None,
            step_results: vec![None], // sized to 1, config now has 3 steps
            started_at: now,
            updated_at: now,
            expires_at: None,
            namespace: "notifications".into(),
            tenant: "tenant-1".into(),
            cancel_reason: None,
            cancelled_by: None,
            cancellation_handoff: None,
            execution_path: Vec::new(),
            parent_chain_id: None,
            parent_step_index: None,
            child_chain_ids: Vec::new(),
            task_id: None,
            parallel_state: None,
            parallel_sub_results: HashMap::new(),
            step_attempts: vec![0],
            step_history: vec![Vec::new()],
            caller: None,
            chain_version: 1,
            config_snapshot: None,
            dispatch_receipt_id: None,
            search_attributes: Default::default(),
            wait_state: None,
        };

        let dag = gw
            .build_chain_dag("dag-grow", Some(&chain_state), 0)
            .await
            .expect("DAG builds without panicking on a grown definition");
        assert!(
            dag.nodes.len() >= 3,
            "all config steps should appear as DAG nodes, got {}",
            dag.nodes.len(),
        );
    }

    // -- Compliance two-phase on the chain step path -------------------------

    fn seed_single_step_chain(
        gw: &crate::gateway::Gateway,
        chain_id: &str,
        caller: Option<acteon_core::Caller>,
    ) -> impl std::future::Future<Output = ()> {
        use acteon_core::{ChainConfig, ChainState, ChainStatus, ChainStepConfig};
        use acteon_state::{KeyKind, StateKey};
        use chrono::Utc;

        gw.set_chain_config(
            ChainConfig::new("compliance-chain").with_step(ChainStepConfig::new(
                "s0",
                "email",
                "send_email",
                serde_json::json!({}),
            )),
        )
        .expect("1-step config is valid");

        let now = Utc::now();
        let chain_state = ChainState {
            state_version: None,
            history_retention: None,
            chain_id: chain_id.to_owned(),
            chain_name: "compliance-chain".into(),
            origin_action: test_action(),
            current_step: 0,
            total_steps: 1,
            status: ChainStatus::Running,
            terminal_outcome: None,
            step_results: vec![None],
            started_at: now,
            updated_at: now,
            expires_at: None,
            namespace: "notifications".into(),
            tenant: "tenant-1".into(),
            cancel_reason: None,
            cancelled_by: None,
            cancellation_handoff: None,
            execution_path: Vec::new(),
            parent_chain_id: None,
            parent_step_index: None,
            child_chain_ids: Vec::new(),
            task_id: None,
            parallel_state: None,
            parallel_sub_results: HashMap::new(),
            step_attempts: vec![0],
            step_history: Vec::new(),
            caller,
            chain_version: 1,
            config_snapshot: None,
            dispatch_receipt_id: None,
            search_attributes: Default::default(),
            wait_state: None,
        };
        let key = StateKey::new("notifications", "tenant-1", KeyKind::Chain, chain_id);
        let store = gw.state_store();
        let json = serde_json::to_string(&chain_state).unwrap();
        async move {
            store.set(&key, &json, None).await.unwrap();
        }
    }

    #[tokio::test]
    async fn compliance_chain_step_intent_failure_aborts_before_execution() {
        // In compliance mode, if a chain step's pre-execution intent record
        // can't be persisted, the step fails closed BEFORE the provider runs.
        let records = Arc::new(Mutex::new(Vec::new()));
        let (gw, captured) = build_compliance_gateway(
            Arc::new(TestAudit {
                fail: true,
                records,
            }),
            Some(acteon_core::ComplianceConfig::new(
                acteon_core::ComplianceMode::Soc2,
            )),
        );
        seed_single_step_chain(&gw, "cc1", None).await;

        let err = gw
            .advance_chain("notifications", "tenant-1", "cc1")
            .await
            .expect_err("chain step intent audit failure must fail closed");
        assert!(
            matches!(err, crate::error::GatewayError::AuditWriteFailed(_)),
            "expected AuditWriteFailed, got {err:?}",
        );
        assert!(
            captured.lock().unwrap().is_empty(),
            "provider must NOT be invoked when the chain-step intent write fails",
        );
    }

    #[tokio::test]
    async fn compliance_chain_step_writes_intent_then_executes() {
        // Healthy audit in compliance mode: the chain step runs and a pending
        // intent record is durably written before the provider is invoked.
        let records = Arc::new(Mutex::new(Vec::new()));
        let (gw, captured) = build_compliance_gateway(
            Arc::new(TestAudit {
                fail: false,
                records: Arc::clone(&records),
            }),
            Some(acteon_core::ComplianceConfig::new(
                acteon_core::ComplianceMode::Soc2,
            )),
        );
        seed_single_step_chain(&gw, "cc2", None).await;

        gw.advance_chain("notifications", "tenant-1", "cc2")
            .await
            .expect("advance_chain succeeds with a healthy audit store");

        assert_eq!(
            captured.lock().unwrap().len(),
            1,
            "provider invoked once for the single chain step",
        );
        assert!(
            records
                .lock()
                .unwrap()
                .iter()
                .any(|r| r.outcome == "pending"),
            "a pending intent record must be written before the step executes",
        );
    }

    #[tokio::test]
    async fn compliance_chain_audit_records_are_durable() {
        // In compliance mode the chain step + terminal audit writes are routed
        // through the sync-aware `emit_audit_record`, so they are AWAITED
        // (durable) rather than best-effort spawned — present synchronously
        // after `advance_chain` returns.
        let records = Arc::new(Mutex::new(Vec::new()));
        let (gw, captured) = build_compliance_gateway(
            Arc::new(TestAudit {
                fail: false,
                records: Arc::clone(&records),
            }),
            Some(acteon_core::ComplianceConfig::new(
                acteon_core::ComplianceMode::Soc2,
            )),
        );
        seed_single_step_chain(&gw, "cc3", None).await;

        gw.advance_chain("notifications", "tenant-1", "cc3")
            .await
            .expect("advance_chain succeeds with a healthy audit store");

        assert_eq!(captured.lock().unwrap().len(), 1, "provider ran once");
        let recs = records.lock().unwrap();
        assert!(
            recs.iter().any(|r| r.outcome == "pending"),
            "pre-execution intent record present",
        );
        // The step outcome record and the terminal summary record both carry
        // verdict "chain" and are non-pending — both must be present durably.
        let chain_records = recs.iter().filter(|r| r.verdict == "chain").count();
        assert!(
            chain_records >= 2,
            "step + terminal chain audit records must be durable; got {chain_records}",
        );
    }

    #[tokio::test]
    async fn compliance_chain_audit_carries_caller_identity() {
        // Chain audit records previously left caller_id/auth_method empty. The
        // initiating caller is now stored on ChainState and stamped onto every
        // chain audit record: the pre-execution intent, the per-step outcome,
        // and the terminal summary.
        let records = Arc::new(Mutex::new(Vec::new()));
        let (gw, _captured) = build_compliance_gateway(
            Arc::new(TestAudit {
                fail: false,
                records: Arc::clone(&records),
            }),
            Some(acteon_core::ComplianceConfig::new(
                acteon_core::ComplianceMode::Soc2,
            )),
        );
        seed_single_step_chain(&gw, "cc-caller", Some(make_caller("alice@corp"))).await;

        gw.advance_chain("notifications", "tenant-1", "cc-caller")
            .await
            .expect("advance_chain succeeds");

        let recs = records.lock().unwrap();
        let chain_recs: Vec<_> = recs
            .iter()
            .filter(|r| r.chain_id.as_deref() == Some("cc-caller"))
            .collect();
        assert!(
            chain_recs.len() >= 3,
            "intent + step + terminal records present; got {}",
            chain_recs.len(),
        );
        assert!(
            chain_recs
                .iter()
                .all(|r| r.caller_id == "alice@corp" && r.auth_method == "api_key"),
            "every chain audit record must attribute the originating caller; got {:?}",
            chain_recs
                .iter()
                .map(|r| (r.caller_id.clone(), r.auth_method.clone()))
                .collect::<Vec<_>>(),
        );
    }

    #[tokio::test]
    async fn compliance_parallel_substep_intent_failure_fails_group_closed_for_retry() {
        use acteon_core::chain::{
            ChainConfig, ChainState, ChainStatus, ChainStepConfig, ParallelFailurePolicy,
            ParallelJoinPolicy, ParallelStepGroup,
        };
        use acteon_state::{KeyKind, StateKey};
        use chrono::Utc;

        // Compliance mode + a failing audit store on a PARALLEL step: the
        // pre-pass aborts the whole group before ANY sub-step provider runs,
        // and the chain is left re-armed (not terminally failed) for retry —
        // symmetric with the sequential path, never a silently-dropped side
        // effect.
        let records = Arc::new(Mutex::new(Vec::new()));
        let (gw, captured) = build_compliance_gateway(
            Arc::new(TestAudit {
                fail: true,
                records,
            }),
            Some(acteon_core::ComplianceConfig::new(
                acteon_core::ComplianceMode::Soc2,
            )),
        );

        let group = ParallelStepGroup {
            steps: vec![
                ChainStepConfig::new("sub-a", "email", "send_email", serde_json::json!({})),
                ChainStepConfig::new("sub-b", "email", "send_email", serde_json::json!({})),
            ],
            join: ParallelJoinPolicy::All,
            on_failure: ParallelFailurePolicy::FailFast,
            timeout_seconds: None,
            max_concurrency: None,
        };
        gw.set_chain_config(
            ChainConfig::new("compliance-parallel")
                .with_step(ChainStepConfig::new_parallel("p0", group)),
        )
        .expect("parallel config is valid");

        let now = Utc::now();
        let chain_state = ChainState {
            state_version: None,
            history_retention: None,
            chain_id: "cp1".into(),
            chain_name: "compliance-parallel".into(),
            origin_action: test_action(),
            current_step: 0,
            total_steps: 1,
            status: ChainStatus::Running,
            terminal_outcome: None,
            step_results: vec![None],
            started_at: now,
            updated_at: now,
            expires_at: None,
            namespace: "notifications".into(),
            tenant: "tenant-1".into(),
            cancel_reason: None,
            cancelled_by: None,
            cancellation_handoff: None,
            execution_path: Vec::new(),
            parent_chain_id: None,
            parent_step_index: None,
            child_chain_ids: Vec::new(),
            task_id: None,
            parallel_state: None,
            parallel_sub_results: HashMap::new(),
            step_attempts: vec![0],
            step_history: Vec::new(),
            caller: None,
            chain_version: 1,
            config_snapshot: None,
            dispatch_receipt_id: None,
            search_attributes: Default::default(),
            wait_state: None,
        };
        let key = StateKey::new("notifications", "tenant-1", KeyKind::Chain, "cp1");
        gw.state_store()
            .set(&key, &serde_json::to_string(&chain_state).unwrap(), None)
            .await
            .unwrap();

        let err = gw
            .advance_chain("notifications", "tenant-1", "cp1")
            .await
            .expect_err("parallel intent failure must fail the group closed");
        assert!(
            matches!(err, crate::error::GatewayError::AuditWriteFailed(_)),
            "expected AuditWriteFailed, got {err:?}",
        );
        assert!(
            captured.lock().unwrap().is_empty(),
            "no sub-step provider may run when the group's intent write fails",
        );

        // The chain must NOT be terminally failed — it stays waiting so the
        // whole group is retried once the audit store recovers.
        let raw = gw.state_store().get(&key).await.unwrap().unwrap();
        let reloaded: ChainState = serde_json::from_str(&raw).unwrap();
        assert_ne!(
            reloaded.status,
            ChainStatus::Failed,
            "a transient audit outage must not terminally fail the chain",
        );
        assert!(
            reloaded.parallel_sub_results.is_empty(),
            "no sub-step may be recorded when the group failed closed",
        );
    }
}
