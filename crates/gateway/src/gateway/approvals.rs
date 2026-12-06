use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use tracing::{error, info, instrument, warn};

use acteon_core::{Action, ActionOutcome, StreamEvent, StreamEventType};
use acteon_executor::ProviderInvocationOrigin;
use acteon_rules::{EvalContext, RuleVerdict};
use acteon_state::{KeyKind, StateKey};

use crate::audit_helpers::{build_audit_record, build_intent_audit_record};
use crate::error::GatewayError;

use super::{Gateway, GatewayListPage};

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

impl Gateway {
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
    pub(super) async fn handle_request_approval(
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
}
