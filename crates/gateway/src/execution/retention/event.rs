//! Internal event membership for appends allocated after a native expiry seal.

use acteon_core::{ChainState, ExecutionEvent, WorkflowExecution};
use acteon_state::{CasResult, KeyKind, StateKey, StateStore};
use serde::{Deserialize, Serialize};

use super::{HistoryRetentionIntent, INTENT_KIND, owner::RetentionOwner};
use crate::{Gateway, GatewayError};

const OWNER_KIND: &str = "exec_history_owner";

#[derive(Serialize, Deserialize)]
struct OwnerDirectory {
    owner: StateKey,
    intent_id: String,
}

struct DirectoryIdentity {
    owner: StateKey,
    intent_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct EventRetention {
    owner: StateKey,
    intent_id: String,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct StoredHistoryEvent {
    #[serde(flatten)]
    pub event: ExecutionEvent,
    #[serde(
        default,
        rename = "__acteon_history_retention",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) retention: Option<EventRetention>,
}

pub(crate) enum AppendScope {
    Open,
    Protected,
    Retained(EventRetention),
    Gone,
}

/// Persist before native owner expiry is applied. This directory only identifies
/// an execution that once existed; it never authorizes an effect or cleanup.
pub(super) async fn ensure_owner(
    state: &dyn StateStore,
    owner: &StateKey,
    intent_id: &str,
) -> Result<(), GatewayError> {
    let key = StateKey::new(
        owner.namespace.clone(),
        owner.tenant.clone(),
        KeyKind::Custom(OWNER_KIND.into()),
        &owner.id,
    );
    let raw = serde_json::to_string(&OwnerDirectory {
        owner: owner.clone(),
        intent_id: intent_id.to_owned(),
    })
    .map_err(|error| GatewayError::ChainError(error.to_string()))?;
    if state.check_and_set(&key, &raw, None).await? {
        return Ok(());
    }
    for _ in 0..5 {
        let Some((stored, version)) = state.get_versioned(&key).await? else {
            if state.check_and_set(&key, &raw, None).await? {
                return Ok(());
            }
            continue;
        };
        let existing = parse_directory(&stored)?;
        if existing.owner != *owner {
            return Err(GatewayError::ChainError(
                "history owner directory identity conflict".into(),
            ));
        }
        match existing.intent_id.as_deref() {
            Some(existing) if existing == intent_id => return Ok(()),
            Some(_) => {
                return Err(GatewayError::ChainError(
                    "history owner directory intent conflict".into(),
                ));
            }
            None => {
                if state.compare_and_swap(&key, version, &raw, None).await? == CasResult::Ok {
                    return Ok(());
                }
            }
        }
    }
    Err(GatewayError::ChainError(
        "history owner directory contention exhausted".into(),
    ))
}

fn parse_directory(raw: &str) -> Result<DirectoryIdentity, GatewayError> {
    if let Ok(directory) = serde_json::from_str::<OwnerDirectory>(raw) {
        return Ok(DirectoryIdentity {
            owner: directory.owner,
            intent_id: Some(directory.intent_id),
        });
    }
    serde_json::from_str::<StateKey>(raw)
        .map(|owner| DirectoryIdentity {
            owner,
            intent_id: None,
        })
        .map_err(|error| GatewayError::ChainError(error.to_string()))
}

fn select<T: RetentionOwner>(owner: &T, expected: &StateKey) -> Result<AppendScope, GatewayError> {
    if owner.key() != *expected {
        return Err(GatewayError::ChainError(
            "history append owner scope mismatch".into(),
        ));
    }
    let Some(marker) = owner.marker().filter(|_| owner.can_expire()) else {
        return Ok(AppendScope::Open);
    };
    if !marker.applied {
        return Err(GatewayError::ChainError(
            "history expiry handoff is still pending".into(),
        ));
    }
    Ok(AppendScope::Retained(EventRetention {
        owner: expected.clone(),
        intent_id: marker.intent_id.clone(),
    }))
}

impl Gateway {
    /// Called after sequence allocation. A subsequent seal therefore includes
    /// this sequence; an already applied seal instead owns it through metadata.
    pub(crate) async fn history_append_scope(
        &self,
        namespace: &str,
        tenant: &str,
        id: &str,
    ) -> Result<AppendScope, GatewayError> {
        let chain_key = StateKey::new(namespace, tenant, KeyKind::Chain, id);
        if let Some(raw) = self.state.get(&chain_key).await? {
            let chain: ChainState = serde_json::from_str(&self.decrypt_state_value(&raw)?)
                .map_err(|error| GatewayError::ChainError(error.to_string()))?;
            let selected = select(&chain, &chain_key)?;
            return Ok(if chain.dispatch_receipt_id.is_some() {
                AppendScope::Protected
            } else {
                selected
            });
        }
        let workflow_key = StateKey::new(
            namespace,
            tenant,
            KeyKind::Custom(crate::workflow::WORKFLOW_EXEC_KIND.into()),
            id,
        );
        if let Some(raw) = self.state.get(&workflow_key).await? {
            let workflow: WorkflowExecution =
                serde_json::from_str(&self.decrypt_state_value(&raw)?)
                    .map_err(|error| GatewayError::ChainError(error.to_string()))?;
            return select(&workflow, &workflow_key);
        }
        let directory = StateKey::new(namespace, tenant, KeyKind::Custom(OWNER_KIND.into()), id);
        if let Some(raw) = self.state.get(&directory).await? {
            let directory = parse_directory(&raw)?;
            if directory.owner != chain_key && directory.owner != workflow_key {
                return Err(GatewayError::ChainError(
                    "history owner directory scope mismatch".into(),
                ));
            }
            return Ok(AppendScope::Gone);
        }
        if let Some((intent, _)) =
            super::cleanup::load(self, &super::policy::receipt_key(&chain_key)).await?
        {
            if intent.owner != chain_key || intent.policy.is_none() {
                return Err(GatewayError::ChainError(
                    "policy history receipt scope mismatch".into(),
                ));
            }
            return Ok(AppendScope::Gone);
        }
        Ok(AppendScope::Open)
    }
}

pub(crate) async fn native_intent(
    gateway: &Gateway,
    namespace: &str,
    tenant: &str,
    id: &str,
) -> Result<Option<HistoryRetentionIntent>, GatewayError> {
    let key = StateKey::new(namespace, tenant, KeyKind::Custom(OWNER_KIND.into()), id);
    let Some(raw) = gateway.state.get(&key).await? else {
        return Ok(None);
    };
    let directory = parse_directory(&raw)?;
    if directory.owner.namespace.as_str() != namespace
        || directory.owner.tenant.as_str() != tenant
        || directory.owner.id != id
    {
        return Err(GatewayError::ChainError(
            "history owner directory scope mismatch".into(),
        ));
    }
    let Some(intent_id) = directory.intent_id else {
        return Ok(None);
    };
    let intent_key = StateKey::new(
        namespace,
        tenant,
        KeyKind::Custom(INTENT_KIND.into()),
        intent_id,
    );
    let Some((intent, _)) = super::cleanup::load(gateway, &intent_key).await? else {
        return Err(GatewayError::ChainError(
            "native history retention intent is missing".into(),
        ));
    };
    if intent.owner != directory.owner || intent.explicit || intent.policy.is_some() {
        return Err(GatewayError::ChainError(
            "native history retention identity mismatch".into(),
        ));
    }
    Ok(Some(intent))
}

impl EventRetention {
    pub(crate) fn new(owner: StateKey, intent_id: String) -> Self {
        Self { owner, intent_id }
    }

    pub(super) fn belongs_to(&self, intent: &HistoryRetentionIntent) -> bool {
        self.owner == intent.owner && self.intent_id == intent.intent_id
    }

    pub(crate) fn key(
        &self,
        namespace: &str,
        tenant: &str,
        id: &str,
    ) -> Result<StateKey, GatewayError> {
        if self.owner.namespace.as_str() != namespace
            || self.owner.tenant.as_str() != tenant
            || self.owner.id != id
        {
            return Err(GatewayError::ChainError(
                "history event retention scope mismatch".into(),
            ));
        }
        Ok(StateKey::new(
            namespace,
            tenant,
            KeyKind::Custom(INTENT_KIND.into()),
            &self.intent_id,
        ))
    }

    pub(crate) async fn expired(
        &self,
        gateway: &Gateway,
        key: &StateKey,
        cache: &mut std::collections::HashMap<String, (StateKey, chrono::DateTime<chrono::Utc>)>,
    ) -> Result<bool, GatewayError> {
        let intent = match cache.entry(key.canonical()) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let Some((intent, _)) = super::cleanup::load(gateway, key).await? else {
                    return Err(GatewayError::ChainError(
                        "history event retention intent is missing".into(),
                    ));
                };
                entry.insert((intent.owner, intent.expires_at))
            }
        };
        if intent.0 != self.owner {
            return Err(GatewayError::ChainError(
                "history event retention identity mismatch".into(),
            ));
        }
        Ok(intent.1 <= gateway.clock.now())
    }
}

pub(super) fn eligible_record(
    gateway: &Gateway,
    intent: &HistoryRetentionIntent,
    raw: &str,
    sequence: u64,
) -> bool {
    let tagged = gateway
        .decrypt_state_value(raw)
        .ok()
        .and_then(|json| serde_json::from_str::<serde_json::Value>(&json).ok())
        .filter(|value| {
            value
                .get("__acteon_history_retention")
                .is_some_and(|retention| !retention.is_null())
        });
    let Some(tagged) = tagged else {
        return sequence <= intent.high_water;
    };
    // Explicit membership must match even below the numeric boundary; an older
    // seal cannot override another generation's ownership or malformed metadata.
    serde_json::from_value::<StoredHistoryEvent>(tagged).is_ok_and(|stored| {
        stored.event.event_id == sequence
            && stored
                .retention
                .is_some_and(|retention| retention.belongs_to(intent))
    })
}
