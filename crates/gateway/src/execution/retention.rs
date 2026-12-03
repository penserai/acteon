//! Durable handoff before native execution expiry. Intent records are retained
//! independently of the canonical record and are the input to bounded cleanup.

use std::time::Duration;

use acteon_core::{ChainState, WorkflowExecution, execution_history::HistoryRetention};
use acteon_state::{CasResult, KeyKind, StateKey, StateStore};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tracing::warn;

use super::{EXEC_HISTORY_SEQ_KIND, sequence};
use crate::{Gateway, GatewayError};

mod cleanup;
mod event;
mod owner;
mod policy;
pub(crate) use cleanup::HistoryCleanupProgress;
pub(crate) use event::{AppendScope, EventRetention, StoredHistoryEvent, native_intent};
use owner::RetentionOwner;
pub(crate) use policy::prepare_policy_deletion;

pub(crate) const INTENT_KIND: &str = "exec_history_retention";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct HistoryRetentionIntent {
    pub owner: StateKey,
    pub intent_id: String,
    pub expires_at: DateTime<Utc>,
    pub high_water: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<policy::PolicyRetention>,
    /// Explicit public TTL ownership is independent of canonical owner state.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub explicit: bool,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub pending: Vec<String>,
    #[serde(default)]
    pub scan_finished: bool,
    #[serde(default)]
    pub completed: bool,
    #[serde(default)]
    pub next_attempt_ms: Option<i64>,
    #[serde(default)]
    pub audit_cursor: Option<String>,
}

pub(crate) fn prepare_marker(
    now: DateTime<Utc>,
    ttl: Duration,
) -> Result<HistoryRetention, GatewayError> {
    let duration = chrono::Duration::from_std(ttl)
        .map_err(|error| GatewayError::ChainError(error.to_string()))?;
    let expires_at = now
        .checked_add_signed(duration)
        .ok_or_else(|| GatewayError::ChainError("history retention deadline overflow".into()))?;
    Ok(HistoryRetention {
        intent_id: uuid::Uuid::now_v7().to_string(),
        expires_at,
        high_water: None,
        applied: false,
    })
}

pub(crate) fn remaining(marker: &HistoryRetention, now: DateTime<Utc>) -> Duration {
    (marker.expires_at - now).to_std().unwrap_or(Duration::ZERO)
}

fn explicit_key(owner: &StateKey) -> StateKey {
    StateKey::new(
        owner.namespace.clone(),
        owner.tenant.clone(),
        KeyKind::Custom(INTENT_KIND.into()),
        format!("explicit:{}", owner.id),
    )
}

pub(crate) async fn prepare_explicit(
    gateway: &Gateway,
    namespace: &str,
    tenant: &str,
    execution_id: &str,
    high_water: u64,
    ttl: Duration,
) -> Result<event::EventRetention, GatewayError> {
    let owner = StateKey::new(namespace, tenant, KeyKind::Chain, execution_id);
    let key = explicit_key(&owner);
    let expires_at = gateway
        .clock
        .now()
        .checked_add_signed(
            chrono::Duration::from_std(ttl)
                .map_err(|error| GatewayError::ChainError(error.to_string()))?,
        )
        .ok_or_else(|| GatewayError::ChainError("history retention deadline overflow".into()))?;
    let mut intent = HistoryRetentionIntent {
        owner: owner.clone(),
        intent_id: key.id.clone(),
        expires_at,
        high_water,
        policy: None,
        explicit: true,
        cursor: None,
        pending: Vec::new(),
        scan_finished: false,
        completed: false,
        next_attempt_ms: None,
        audit_cursor: None,
    };
    let deadline = save_intent(gateway.state.as_ref(), &key, &mut intent).await?;
    if let Err(error) = gateway
        .state
        .index_timeout(&key, deadline.timestamp_millis())
        .await
    {
        warn!(%error, execution_id, "explicit history retention hint requires repair");
    }
    Ok(event::EventRetention::new(owner, key.id))
}

pub(crate) async fn explicit_intent(
    gateway: &Gateway,
    namespace: &str,
    tenant: &str,
    execution_id: &str,
) -> Result<Option<HistoryRetentionIntent>, GatewayError> {
    let owner = StateKey::new(namespace, tenant, KeyKind::Chain, execution_id);
    let key = explicit_key(&owner);
    let Some((intent, _)) = cleanup::load(gateway, &key).await? else {
        return Ok(None);
    };
    if !intent.explicit || intent.owner != owner || intent.policy.is_some() {
        return Err(GatewayError::ChainError(
            "explicit history retention identity mismatch".into(),
        ));
    }
    Ok(Some(intent))
}

async fn ensure_intent(
    state: &dyn StateStore,
    owner: &StateKey,
    marker: &HistoryRetention,
) -> Result<(), GatewayError> {
    let counter = StateKey::new(
        owner.namespace.clone(),
        owner.tenant.clone(),
        KeyKind::Custom(EXEC_HISTORY_SEQ_KIND.into()),
        &owner.id,
    );
    let high_water = marker.high_water.ok_or_else(|| {
        GatewayError::ChainError("history retention watermark is not committed".into())
    })?;
    // Do not create a cleanup watermark while its sequence identity can expire.
    let high_water = sequence::retain(state, &counter, high_water).await?;
    let key = StateKey::new(
        owner.namespace.clone(),
        owner.tenant.clone(),
        KeyKind::Custom(INTENT_KIND.into()),
        &marker.intent_id,
    );
    let mut intent = HistoryRetentionIntent {
        owner: owner.clone(),
        intent_id: marker.intent_id.clone(),
        expires_at: marker.expires_at,
        high_water,
        policy: None,
        explicit: false,
        cursor: None,
        pending: Vec::new(),
        scan_finished: false,
        completed: false,
        next_attempt_ms: None,
        audit_cursor: None,
    };
    let deadline = save_intent(state, &key, &mut intent).await?;
    event::ensure_owner(state, owner, &marker.intent_id).await?;
    // Canonical intent is durable. The independent bounded audit restores
    // missing hints; the hint acknowledgement is not this commit.
    if let Err(error) = state.index_timeout(&key, deadline.timestamp_millis()).await {
        warn!(%error, intent_id = %marker.intent_id, "history retention hint requires repair");
    }
    Ok(())
}

pub(super) async fn save_intent(
    state: &dyn StateStore,
    key: &StateKey,
    intent: &mut HistoryRetentionIntent,
) -> Result<DateTime<Utc>, GatewayError> {
    for _ in 0..5 {
        let raw = serde_json::to_string(intent)
            .map_err(|error| GatewayError::ChainError(error.to_string()))?;
        if state.check_and_set(key, &raw, None).await? {
            return Ok(intent.expires_at);
        }
        let Some((existing, version)) = state.get_versioned(key).await? else {
            continue;
        };
        let existing: HistoryRetentionIntent = serde_json::from_str(&existing)
            .map_err(|error| GatewayError::ChainError(error.to_string()))?;
        if existing.owner != intent.owner
            || existing.intent_id != intent.intent_id
            || existing.explicit != intent.explicit
            || existing.policy != intent.policy
        {
            return Err(GatewayError::ChainError(
                "history retention intent identity conflict".into(),
            ));
        }
        intent.high_water = intent.high_water.max(existing.high_water);
        intent.expires_at = intent.expires_at.max(existing.expires_at);
        if intent.high_water == existing.high_water && intent.expires_at == existing.expires_at {
            return Ok(existing.expires_at);
        }
        let raw = serde_json::to_string(intent)
            .map_err(|error| GatewayError::ChainError(error.to_string()))?;
        if state.compare_and_swap(key, version, &raw, None).await? == CasResult::Ok {
            return Ok(intent.expires_at);
        }
    }
    Err(GatewayError::ChainError(
        "history retention intent contention exhausted".into(),
    ))
}

impl Gateway {
    pub(crate) async fn finish_chain_history_retention(
        &self,
        chain: &mut ChainState,
    ) -> Result<bool, GatewayError> {
        self.finish_history_retention(chain).await
    }

    pub(crate) async fn finish_workflow_history_retention(
        &self,
        workflow: &mut WorkflowExecution,
    ) -> Result<bool, GatewayError> {
        self.finish_history_retention(workflow).await
    }

    async fn finish_history_retention<T: RetentionOwner>(
        &self,
        owner: &mut T,
    ) -> Result<bool, GatewayError> {
        let Some(marker) = owner.marker() else {
            return Ok(false);
        };
        if marker.applied || !owner.can_expire() {
            return Ok(false);
        }
        if marker.high_water.is_none() {
            self.seal_history_watermark(owner).await?;
        }
        let marker = owner.marker().expect("marker retained");
        ensure_intent(self.state.as_ref(), &owner.key(), marker).await?;
        let ttl = remaining(marker, self.clock.now());
        let mut applied = owner.clone();
        applied.marker_mut().expect("marker checked").applied = true;
        self.commit_history_owner(owner, applied, Some(ttl)).await?;
        Ok(true)
    }

    async fn seal_history_watermark<T: RetentionOwner>(
        &self,
        owner: &mut T,
    ) -> Result<(), GatewayError> {
        let key = owner.key();
        let counter = StateKey::new(
            key.namespace,
            key.tenant,
            KeyKind::Custom(EXEC_HISTORY_SEQ_KIND.into()),
            key.id,
        );
        let high_water = self
            .state
            .get(&counter)
            .await?
            .map_or(Ok(0), |raw| raw.parse::<u64>())
            .map_err(|error| {
                GatewayError::ChainError(format!("invalid history counter: {error}"))
            })?;
        let high_water = sequence::retain(self.state.as_ref(), &counter, high_water).await?;
        let mut sealed = owner.clone();
        sealed.marker_mut().expect("prepared marker").high_water = Some(high_water);
        self.commit_history_owner(owner, sealed, None).await
    }

    async fn commit_history_owner<T: RetentionOwner>(
        &self,
        owner: &mut T,
        mut next: T,
        ttl: Option<Duration>,
    ) -> Result<(), GatewayError> {
        let version = owner.version().ok_or_else(|| {
            GatewayError::ChainError("history retention owner has no version".into())
        })?;
        let raw = serde_json::to_string(&next)
            .map_err(|error| GatewayError::ChainError(error.to_string()))?;
        let stored = self.encrypt_state_value(&raw)?;
        if self
            .state
            .compare_and_swap(&owner.key(), version, &stored, ttl)
            .await?
            != CasResult::Ok
        {
            return Err(GatewayError::ChainError(
                "execution changed during history expiry handoff".into(),
            ));
        }
        next.set_version(version + 1);
        *owner = next;
        Ok(())
    }
}
