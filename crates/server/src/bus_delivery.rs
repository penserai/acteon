//! Domain validation shared by foreground bus delivery and recovery.

use acteon_bus::{BusMessage, DeliveryReceipt, SharedBackend};
use acteon_core::{BusApproval, BusApprovalEnvelope, BusApprovalStatus, PauseKind};
use acteon_state::{CasResult, KeyKind, StateKey, StateStore};
use std::sync::Arc;

use crate::bus_operations::topic_schema::{DeliveryValidationError, validate_payload};

const MAX_DECISION_CAS_ATTEMPTS: usize = 8;

/// Approval-domain owner used by both HTTP decisions and background recovery.
/// It exposes only the state and transport capabilities needed by approval
/// transitions; callers cannot reach the server's unrestricted `AppState`.
#[derive(Clone)]
pub(crate) struct ApprovalOperations {
    store: Arc<dyn StateStore>,
    backend: SharedBackend,
}

impl ApprovalOperations {
    pub(crate) fn new(store: Arc<dyn StateStore>, backend: SharedBackend) -> Self {
        Self { store, backend }
    }

    pub(crate) fn state_store(&self) -> &dyn StateStore {
        &*self.store
    }

    pub(crate) fn backend(&self) -> &SharedBackend {
        &self.backend
    }

    pub(crate) async fn deliver(
        &self,
        namespace: &str,
        tenant: &str,
        approval_id: &str,
        explicit_retry: bool,
    ) -> Result<ApprovalDelivery, ApprovalDeliveryError> {
        deliver_approval(
            &*self.store,
            &self.backend,
            namespace,
            tenant,
            approval_id,
            explicit_retry,
        )
        .await
    }

    pub(crate) async fn claim_for_delivery(
        &self,
        namespace: &str,
        tenant: &str,
        approval_id: &str,
        decided_by: &str,
        decision_note: Option<&str>,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<ApprovalClaim, ApprovalDecisionError> {
        let key = StateKey::new(namespace, tenant, KeyKind::BusApproval, approval_id);
        for _ in 0..MAX_DECISION_CAS_ATTEMPTS {
            let (raw, version) = self
                .store
                .get_versioned(&key)
                .await?
                .ok_or(ApprovalDecisionError::Missing)?;
            let mut approval: BusApproval = serde_json::from_str(&raw)?;
            validate_approval_identity(&approval, namespace, tenant, approval_id)?;
            match approval.status {
                BusApprovalStatus::Approving => {
                    return Ok(ApprovalClaim {
                        approval,
                        newly_claimed: false,
                    });
                }
                BusApprovalStatus::Pending => {}
                status => return Err(ApprovalDecisionError::Terminal(status)),
            }
            if approval.expires_at < now {
                return Err(ApprovalDecisionError::Expired(approval.expires_at));
            }
            approval.status = BusApprovalStatus::Approving;
            approval.decided_by = Some(decided_by.to_owned());
            approval.decided_at = Some(now);
            approval.decision_note = decision_note.map(ToOwned::to_owned);
            let payload = serde_json::to_string(&approval)?;
            if matches!(
                self.store
                    .compare_and_swap(&key, version, &payload, None)
                    .await?,
                CasResult::Ok
            ) {
                self.clear_pending_index(namespace, tenant, approval_id)
                    .await;
                return Ok(ApprovalClaim {
                    approval,
                    newly_claimed: true,
                });
            }
        }
        Err(ApprovalDecisionError::Conflict)
    }

    pub(crate) async fn reject(
        &self,
        namespace: &str,
        tenant: &str,
        approval_id: &str,
        decided_by: &str,
        decision_note: Option<&str>,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<BusApproval, ApprovalDecisionError> {
        let key = StateKey::new(namespace, tenant, KeyKind::BusApproval, approval_id);
        for _ in 0..MAX_DECISION_CAS_ATTEMPTS {
            let (raw, version) = self
                .store
                .get_versioned(&key)
                .await?
                .ok_or(ApprovalDecisionError::Missing)?;
            let mut approval: BusApproval = serde_json::from_str(&raw)?;
            validate_approval_identity(&approval, namespace, tenant, approval_id)?;
            if approval.status != BusApprovalStatus::Pending {
                return Err(ApprovalDecisionError::NotPending(approval.status));
            }
            approval.status = BusApprovalStatus::Rejected;
            approval.decided_by = Some(decided_by.to_owned());
            approval.decided_at = Some(now);
            approval.decision_note = decision_note.map(ToOwned::to_owned);
            let payload = serde_json::to_string(&approval)?;
            if matches!(
                self.store
                    .compare_and_swap(&key, version, &payload, None)
                    .await?,
                CasResult::Ok
            ) {
                self.clear_pending_index(namespace, tenant, approval_id)
                    .await;
                return Ok(approval);
            }
        }
        Err(ApprovalDecisionError::Conflict)
    }

    async fn clear_pending_index(&self, namespace: &str, tenant: &str, approval_id: &str) {
        let key = StateKey::new(namespace, tenant, KeyKind::PendingBusApprovals, approval_id);
        if let Err(error) = self.store.delete(&key).await {
            tracing::warn!(approval_id, %error, "failed to clear pending approval index");
        }
    }
}

pub(crate) struct ApprovalClaim {
    pub approval: BusApproval,
    pub newly_claimed: bool,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ApprovalDecisionError {
    #[error("approval not found")]
    Missing,
    #[error("approval identity or kind does not match its storage scope")]
    InvalidIdentity,
    #[error("approval expired at {0}")]
    Expired(chrono::DateTime<chrono::Utc>),
    #[error("approval is already in terminal status {0:?}")]
    Terminal(BusApprovalStatus),
    #[error("approval cannot be rejected from status {0:?}")]
    NotPending(BusApprovalStatus),
    #[error("approval changed concurrently; retry")]
    Conflict,
    #[error(transparent)]
    State(#[from] acteon_state::StateError),
    #[error(transparent)]
    Decode(#[from] serde_json::Error),
}

fn validate_approval_identity(
    approval: &BusApproval,
    namespace: &str,
    tenant: &str,
    approval_id: &str,
) -> Result<(), ApprovalDecisionError> {
    if approval.namespace != namespace
        || approval.tenant != tenant
        || approval.approval_id != approval_id
        || approval.kind != PauseKind::OperatorApproval
    {
        return Err(ApprovalDecisionError::InvalidIdentity);
    }
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ApprovalDeliveryError {
    #[error(transparent)]
    Validation(#[from] DeliveryValidationError),
    #[error(transparent)]
    State(#[from] acteon_state::StateError),
    #[error(transparent)]
    Decode(#[from] serde_json::Error),
    #[error("approval changed, is missing, or requires an explicit retry")]
    Conflict,
    #[error("produce failed; approval remains Approving and will be retried: {0}")]
    Transport(#[from] acteon_bus::BusError),
}

pub(crate) struct ApprovalDelivery {
    pub approval: BusApproval,
    pub receipt: DeliveryReceipt,
    pub conversation_id: String,
    pub call_id: String,
    /// False means publication succeeded but durable finalization is uncertain.
    pub finalized: bool,
}

/// Deliver a claimed approval. Both HTTP and recovery use this operation; only
/// an explicit operator retry may resume a durably blocked attempt. Re-read the
/// row rather than trusting a potentially stale scan or HTTP snapshot.
pub(crate) async fn deliver_approval(
    store: &dyn StateStore,
    backend: &SharedBackend,
    namespace: &str,
    tenant: &str,
    approval_id: &str,
    explicit_retry: bool,
) -> Result<ApprovalDelivery, ApprovalDeliveryError> {
    let key = StateKey::new(namespace, tenant, KeyKind::BusApproval, approval_id);
    let (raw, version) = store
        .get_versioned(&key)
        .await?
        .ok_or(ApprovalDeliveryError::Conflict)?;
    let mut approval: BusApproval = serde_json::from_str(&raw)?;
    if approval.status != BusApprovalStatus::Approving
        || approval.approval_id != approval_id
        || (!explicit_retry && approval.delivery_error.is_some())
    {
        return Err(ApprovalDeliveryError::Conflict);
    }
    let prepared = match prepare_approval(store, namespace, tenant, &approval).await {
        Ok(prepared) => prepared,
        Err(error) => {
            // Storage availability is transient. Invalid payloads or durable
            // configuration are operator-visible refusals. Never overwrite a
            // concurrent successful attempt with an obsolete validation result.
            if !matches!(error, DeliveryValidationError::State(_)) {
                approval.delivery_error = Some(error.to_string().chars().take(1024).collect());
                let payload = serde_json::to_string(&approval)?;
                store
                    .compare_and_swap(&key, version, &payload, None)
                    .await?;
            }
            return Err(error.into());
        }
    };
    approval.delivery_error = None;
    let payload = serde_json::to_string(&approval)?;
    // Fence a stale preparation and durably clear any previous refusal before
    // transport starts, so a crash or transport failure remains recoverable.
    if !matches!(
        store
            .compare_and_swap(&key, version, &payload, None)
            .await?,
        CasResult::Ok
    ) {
        return Err(ApprovalDeliveryError::Conflict);
    }
    let receipt = backend.produce(prepared.message).await?;
    let finalized = match finalize_approval(store, &key, &receipt).await {
        Ok(current) => {
            approval = current;
            true
        }
        Err(error) => {
            tracing::warn!(approval_id, partition = receipt.partition, offset = receipt.offset,
                %error, "approval published; durable finalization is uncertain");
            false
        }
    };
    Ok(ApprovalDelivery {
        approval,
        receipt,
        conversation_id: prepared.conversation_id,
        call_id: prepared.call_id,
        finalized,
    })
}

/// Preserve the first durable receipt and original decision identity. A failed
/// write may have committed (lost acknowledgement); report uncertainty rather
/// than inventing an Approved view or a different decision actor.
async fn finalize_approval(
    store: &dyn StateStore,
    key: &StateKey,
    receipt: &DeliveryReceipt,
) -> Result<BusApproval, ApprovalDeliveryError> {
    for _ in 0..3 {
        let (raw, version) = store
            .get_versioned(key)
            .await?
            .ok_or(ApprovalDeliveryError::Conflict)?;
        let mut current: BusApproval = serde_json::from_str(&raw)?;
        match current.status {
            BusApprovalStatus::Approved => return Ok(current),
            BusApprovalStatus::Approving => {}
            _ => return Err(ApprovalDeliveryError::Conflict),
        }
        current.status = BusApprovalStatus::Approved;
        current.delivery_error = None;
        current.produced_partition = Some(receipt.partition);
        current.produced_offset = Some(receipt.offset);
        current.produced_at = Some(receipt.timestamp);
        let payload = serde_json::to_string(&current)?;
        if matches!(
            store.compare_and_swap(key, version, &payload, None).await?,
            CasResult::Ok
        ) {
            return Ok(current);
        }
    }
    Err(ApprovalDeliveryError::Conflict)
}

pub(crate) struct PreparedApproval {
    pub message: BusMessage,
    pub conversation_id: String,
    pub call_id: String,
}

/// Prepare the exact same validated envelope for manual and recovered delivery.
pub(crate) async fn prepare_approval(
    store: &dyn StateStore,
    namespace: &str,
    tenant: &str,
    approval: &BusApproval,
) -> Result<PreparedApproval, DeliveryValidationError> {
    if approval.namespace != namespace
        || approval.tenant != tenant
        || approval.kind != PauseKind::OperatorApproval
    {
        return Err(DeliveryValidationError::Configuration(
            "approval identity or kind does not match delivery scope".into(),
        ));
    }
    let (Some(conversation_id), Some(BusApprovalEnvelope::ToolCall(envelope))) =
        (&approval.conversation_id, &approval.envelope)
    else {
        return Err(DeliveryValidationError::Configuration(
            "operator approval is missing its conversation or envelope".into(),
        ));
    };
    let conversation =
        crate::bus_operations::agent_conversation::load(store, namespace, tenant, conversation_id)
            .await
            .map_err(|error| match error {
                crate::bus_operations::agent_conversation::ConversationLoadError::State(error) => {
                    DeliveryValidationError::State(error)
                }
                crate::bus_operations::agent_conversation::ConversationLoadError::Decode(error) => {
                    DeliveryValidationError::Decode(error)
                }
                other => DeliveryValidationError::Configuration(other.to_string()),
            })?;
    let payload = serde_json::to_value(envelope)?;
    let topic = conversation.effective_events_topic();
    validate_payload(store, namespace, tenant, &topic, &payload).await?;
    let mut message = BusMessage::new(topic, payload).with_key(conversation_id);
    message
        .headers
        .insert("acteon.conversation.id".into(), conversation_id.clone());
    if let Some(sender) = &envelope.sender {
        message
            .headers
            .insert("acteon.conversation.sender".into(), sender.clone());
    }
    message
        .headers
        .insert("acteon.envelope.kind".into(), "tool_call".into());
    message
        .headers
        .insert("acteon.tool.call_id".into(), envelope.call_id.clone());
    if let Some(correlation) = &envelope.correlation_id {
        message
            .headers
            .insert("acteon.correlation_id".into(), correlation.clone());
    }
    if let Some(reply_to) = &envelope.reply_to {
        message
            .headers
            .insert("acteon.reply_to".into(), reply_to.clone());
    }
    message
        .headers
        .insert("acteon.approval.id".into(), approval.approval_id.clone());
    Ok(PreparedApproval {
        message,
        conversation_id: conversation_id.clone(),
        call_id: envelope.call_id.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use acteon_core::{Schema, Topic};
    use acteon_state_memory::MemoryStateStore;

    async fn save_topic(store: &MemoryStateStore, topic: &Topic) {
        store
            .set(
                &StateKey::new("ns", "tenant", KeyKind::BusTopic, topic.kafka_topic_name()),
                &serde_json::to_string(topic).unwrap(),
                None,
            )
            .await
            .unwrap();
    }

    async fn save_schema(store: &MemoryStateStore, schema: &Schema) {
        store
            .set(
                &StateKey::new("ns", "tenant", KeyKind::BusSchema, schema.id()),
                &serde_json::to_string(schema).unwrap(),
                None,
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn only_registered_unbound_topics_skip_validation() {
        let store = MemoryStateStore::new();
        let mut topic = Topic::new("events", "ns", "tenant");
        let name = topic.kafka_topic_name();
        let payload = serde_json::json!({});
        assert!(
            validate_payload(&store, "ns", "tenant", &name, &payload)
                .await
                .is_err()
        );
        save_topic(&store, &topic).await;
        validate_payload(&store, "ns", "tenant", &name, &payload)
            .await
            .unwrap();
        topic.schema_subject = Some("events".into());
        save_topic(&store, &topic).await;
        assert!(
            validate_payload(&store, "ns", "tenant", &name, &payload)
                .await
                .is_err()
        );
        topic.schema_version = Some(1);
        save_topic(&store, &topic).await;
        assert!(
            validate_payload(&store, "ns", "tenant", &name, &payload)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn retries_observe_current_binding_and_preserve_violation_details() {
        let store = MemoryStateStore::new();
        let mut topic = Topic::new("events", "ns", "tenant");
        topic.schema_subject = Some("events".into());
        topic.schema_version = Some(1);
        save_topic(&store, &topic).await;
        let schema = Schema::new(
            "events",
            1,
            "ns",
            "tenant",
            serde_json::json!({
                "type": "object", "properties": {"amount": {"type": "integer"}},
            }),
        );
        save_schema(&store, &schema).await;
        let payload = serde_json::json!({"amount": "invalid"});
        let error = validate_payload(&store, "ns", "tenant", &topic.kafka_topic_name(), &payload)
            .await
            .unwrap_err();
        let DeliveryValidationError::InvalidPayload {
            subject,
            version,
            issues,
        } = error
        else {
            panic!("expected payload violation");
        };
        assert_eq!(subject, "events");
        assert_eq!(version, 1);
        assert_eq!(issues[0].path, "/amount");

        let replacement = Schema::new("events", 2, "ns", "tenant", serde_json::json!(true));
        save_schema(&store, &replacement).await;
        topic.schema_version = Some(2);
        save_topic(&store, &topic).await;
        validate_payload(&store, "ns", "tenant", &topic.kafka_topic_name(), &payload)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn corrupt_or_foreign_records_never_disable_validation() {
        let store = MemoryStateStore::new();
        let mut topic = Topic::new("events", "ns", "tenant");
        let name = topic.kafka_topic_name();
        let key = StateKey::new("ns", "tenant", KeyKind::BusTopic, &name);
        store.set(&key, "broken", None).await.unwrap();
        let payload = serde_json::json!({});
        assert!(
            validate_payload(&store, "ns", "tenant", &name, &payload)
                .await
                .is_err()
        );
        let foreign = Topic::new("events", "ns", "other-tenant");
        store
            .set(&key, &serde_json::to_string(&foreign).unwrap(), None)
            .await
            .unwrap();
        assert!(
            validate_payload(&store, "ns", "tenant", &name, &payload)
                .await
                .is_err()
        );

        topic.schema_subject = Some("events".into());
        topic.schema_version = Some(1);
        save_topic(&store, &topic).await;
        let foreign_schema =
            Schema::new("events", 1, "ns", "other-tenant", serde_json::json!(true));
        save_schema(&store, &foreign_schema).await;
        assert!(
            validate_payload(&store, "ns", "tenant", &name, &payload)
                .await
                .is_err()
        );
    }
}
