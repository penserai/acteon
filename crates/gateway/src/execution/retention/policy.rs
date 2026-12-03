//! Prepare a policy cleanup receipt for atomic publication with owner deletion.

use acteon_core::{RetentionPolicy, execution_history::HistoryRetention};
use acteon_state::{KeyKind, StateKey, StateStore};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::{HistoryRetentionIntent, INTENT_KIND};
use crate::{
    Gateway, GatewayError,
    execution::{EXEC_HISTORY_SEQ_KIND, sequence},
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PolicyRetention {
    pub source: StateKey,
    pub started_at: DateTime<Utc>,
}

pub(crate) struct PreparedPolicyDeletion {
    pub receipt_key: StateKey,
    pub intent: HistoryRetentionIntent,
    pub counter_key: StateKey,
    pub counter_value: String,
    pub counter_version: u64,
}

pub(super) fn receipt_key(owner: &StateKey) -> StateKey {
    StateKey::new(
        owner.namespace.clone(),
        owner.tenant.clone(),
        KeyKind::Custom(INTENT_KIND.into()),
        format!("policy:{}", owner.id),
    )
}

/// This only pins sequence identity and returns a candidate receipt. The caller
/// must publish it through `delete_with_receipt`, never a standalone write.
pub(crate) async fn prepare_policy_deletion(
    state: &dyn StateStore,
    owner: &StateKey,
    policy: StateKey,
    started_at: DateTime<Utc>,
    native: Option<&HistoryRetention>,
    now: DateTime<Utc>,
) -> Result<PreparedPolicyDeletion, GatewayError> {
    let counter = StateKey::new(
        owner.namespace.clone(),
        owner.tenant.clone(),
        KeyKind::Custom(EXEC_HISTORY_SEQ_KIND.into()),
        &owner.id,
    );
    let high_water = state
        .get(&counter)
        .await?
        .map_or(Ok(0), |value| value.parse::<u64>())
        .map_err(|e| GatewayError::ChainError(format!("invalid history counter: {e}")))?
        .max(native.and_then(|marker| marker.high_water).unwrap_or(0));
    sequence::retain(state, &counter, high_water).await?;
    let (counter_value, counter_version) =
        state.get_versioned(&counter).await?.ok_or_else(|| {
            GatewayError::ChainError("history counter disappeared before policy deletion".into())
        })?;
    let sealed = counter_value
        .parse::<u64>()
        .map_err(|e| GatewayError::ChainError(format!("invalid history counter: {e}")))?;
    if sealed < high_water {
        return Err(GatewayError::ChainError(
            "history counter regressed before policy deletion".into(),
        ));
    }
    let key = receipt_key(owner);
    let intent = HistoryRetentionIntent {
        owner: owner.clone(),
        intent_id: key.id.clone(),
        expires_at: native.map_or(now, |marker| marker.expires_at.max(now)),
        high_water: sealed,
        policy: Some(PolicyRetention {
            source: policy,
            started_at,
        }),
        explicit: false,
        cursor: None,
        pending: Vec::new(),
        scan_finished: false,
        completed: false,
        next_attempt_ms: None,
        audit_cursor: None,
    };
    Ok(PreparedPolicyDeletion {
        receipt_key: key,
        intent,
        counter_key: counter,
        counter_value,
        counter_version,
    })
}

impl PolicyRetention {
    pub(super) async fn permits_cleanup(
        &self,
        gateway: &Gateway,
        owner: &StateKey,
    ) -> Result<bool, GatewayError> {
        if self.source.kind != KeyKind::Retention {
            return Err(GatewayError::ChainError(
                "invalid history retention policy source".into(),
            ));
        }
        let Some(raw) = gateway.state.get(&self.source).await? else {
            return Ok(false);
        };
        let policy: RetentionPolicy =
            serde_json::from_str(&raw).map_err(|e| GatewayError::ChainError(e.to_string()))?;
        if policy.namespace != owner.namespace.as_str() || policy.tenant != owner.tenant.as_str() {
            return Err(GatewayError::ChainError(
                "history retention policy scope mismatch".into(),
            ));
        }
        let deadline = policy
            .state_ttl_seconds
            .and_then(|seconds| i64::try_from(seconds).ok())
            .and_then(chrono::Duration::try_seconds)
            .and_then(|duration| self.started_at.checked_add_signed(duration));
        Ok(policy.enabled
            && !policy.compliance_hold
            && deadline.is_some_and(|deadline| deadline < gateway.clock.now()))
    }
}
