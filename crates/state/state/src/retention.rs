//! Atomic ownership of persisted retention policies and their scope pointers.
//! Legacy bare-ID pointers remain readable. Every mutation uses the exact
//! authorized record incarnation; a stale request cannot replace a recreated ID.

use acteon_core::RetentionPolicy;

use crate::{
    BatchChange, BatchCondition, ConditionalMutation, KeyKind, PublicationRevision, StateError,
    StateKey, StateStore,
};

#[derive(Debug, thiserror::Error)]
pub enum RetentionError {
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Store(#[from] StateError),
}

#[must_use]
pub fn policy_key(id: &str) -> StateKey {
    StateKey::new("_system", "_retention", KeyKind::Retention, id)
}

#[must_use]
pub fn index_key(namespace: &str, tenant: &str) -> StateKey {
    StateKey::new(
        "_system",
        "_retention",
        KeyKind::Retention,
        format!("idx:{namespace}:{tenant}"),
    )
}

mod read;
pub use read::load_scope;

/// Retained across deletion/recreation so scope readers cannot accept an ABA.
#[must_use]
pub fn revision_key(namespace: &str, tenant: &str) -> StateKey {
    StateKey::new(
        "_system",
        "_retention",
        KeyKind::Custom("retention_scope_revision_v1".into()),
        serde_json::to_string(&(namespace, tenant)).expect("string tuple serializes"),
    )
}

pub struct Observed {
    key: StateKey,
    raw: String,
    version: u64,
    value: RetentionPolicy,
}
impl Observed {
    #[must_use]
    pub fn value(&self) -> &RetentionPolicy {
        &self.value
    }
    fn condition(&self) -> BatchCondition<'_> {
        BatchCondition::Matches {
            version: self.version,
            value: &self.raw,
        }
    }
}

pub async fn load(store: &dyn StateStore, id: &str) -> Result<Option<Observed>, RetentionError> {
    let key = policy_key(id);
    let Some((raw, version)) = store.get_versioned(&key).await? else {
        return Ok(None);
    };
    let value: RetentionPolicy =
        serde_json::from_str(&raw).map_err(|error| StateError::Serialization(error.to_string()))?;
    if value.id != id {
        return Err(
            StateError::Serialization("retention canonical identity mismatch".into()).into(),
        );
    }
    Ok(Some(Observed {
        key,
        raw,
        version,
        value,
    }))
}

fn encode(policy: &RetentionPolicy) -> Result<String, RetentionError> {
    if [
        policy.audit_ttl_seconds,
        policy.state_ttl_seconds,
        policy.event_ttl_seconds,
        policy.timeline_ttl_seconds,
        policy.cdc_ledger_ttl_seconds,
        policy.cdc_archive_ttl_seconds,
    ]
    .into_iter()
    .flatten()
    .any(|ttl| ttl == 0 || ttl > 315_576_000)
    {
        return Err(RetentionError::Invalid(
            "retention TTL must be between one second and ten years".into(),
        ));
    }
    serde_json::to_string(policy)
        .map_err(|error| StateError::Serialization(error.to_string()).into())
}

pub async fn create(
    store: &dyn StateStore,
    policy: &RetentionPolicy,
) -> Result<(), RetentionError> {
    // Existing composite keys remain supported through observed mutations, but
    // new records cannot introduce namespace/tenant aliases or index-key IDs.
    if policy.id.is_empty()
        || policy.id.starts_with("idx:")
        || [&policy.namespace, &policy.tenant]
            .iter()
            .any(|part| part.is_empty() || part.chars().any(|c| c == ':' || c.is_control()))
    {
        return Err(RetentionError::Invalid(
            "retention identity or scope contains an empty or reserved component".into(),
        ));
    }
    let key = policy_key(&policy.id);
    let index = index_key(&policy.namespace, &policy.tenant);
    let raw = encode(policy)?;
    let revision =
        PublicationRevision::read(store, revision_key(&policy.namespace, &policy.tenant)).await?;
    if !crate::catalog_index::commit(
        store,
        &[
            ConditionalMutation {
                key: &key,
                condition: BatchCondition::Absent,
                change: BatchChange::Put(&raw),
            },
            ConditionalMutation {
                key: &index,
                condition: BatchCondition::Absent,
                change: BatchChange::Put(&policy.id),
            },
            revision.mutation(),
        ],
    )
    .await?
    {
        return Err(RetentionError::Conflict(
            "retention policy ID or namespace/tenant already exists".into(),
        ));
    }
    Ok(())
}

fn condition(observed: Option<&(String, u64)>) -> BatchCondition<'_> {
    observed.map_or(BatchCondition::Absent, |(raw, version)| {
        BatchCondition::Matches {
            version: *version,
            value: raw,
        }
    })
}

/// False requires the caller to reload and reauthorize before reapplying a patch.
/// A missing legacy pointer is repaired, but another policy's pointer is never
/// replaced. Such duplicate legacy records must be inspected and reconciled.
pub async fn replace_observed(
    store: &dyn StateStore,
    observed: &Observed,
    replacement: &RetentionPolicy,
) -> Result<bool, RetentionError> {
    let old = observed.value();
    if old.id != replacement.id
        || old.namespace != replacement.namespace
        || old.tenant != replacement.tenant
        || old.created_at != replacement.created_at
    {
        return Err(RetentionError::Conflict(
            "retention identity and scope are immutable".into(),
        ));
    }
    let raw = encode(replacement)?;
    let revision =
        PublicationRevision::read(store, revision_key(&old.namespace, &old.tenant)).await?;
    let index = index_key(&old.namespace, &old.tenant);
    let prior = store.get_versioned(&index).await?;
    if prior.as_ref().is_some_and(|(id, _)| id != &old.id) {
        return Err(RetentionError::Conflict(
            "retention scope points to another policy; reconcile legacy duplicates first".into(),
        ));
    }
    Ok(crate::catalog_index::commit(
        store,
        &[
            ConditionalMutation {
                key: &observed.key,
                condition: observed.condition(),
                change: BatchChange::Put(&raw),
            },
            ConditionalMutation {
                key: &index,
                condition: condition(prior.as_ref()),
                change: BatchChange::Put(&old.id),
            },
            revision.mutation(),
        ],
    )
    .await?)
}

/// Delete a canonical orphan without erasing the surviving policy's pointer.
/// Both the pointer observation and authorized canonical incarnation are fenced.
pub async fn delete_observed(
    store: &dyn StateStore,
    observed: &Observed,
) -> Result<bool, RetentionError> {
    let policy = observed.value();
    let revision =
        PublicationRevision::read(store, revision_key(&policy.namespace, &policy.tenant)).await?;
    let index = index_key(&policy.namespace, &policy.tenant);
    let prior = store.get_versioned(&index).await?;
    let change = if prior.as_ref().is_some_and(|(id, _)| id == &policy.id) {
        BatchChange::Delete
    } else {
        BatchChange::Keep
    };
    Ok(crate::catalog_index::commit(
        store,
        &[
            ConditionalMutation {
                key: &observed.key,
                condition: observed.condition(),
                change: BatchChange::Delete,
            },
            ConditionalMutation {
                key: &index,
                condition: condition(prior.as_ref()),
                change,
            },
            revision.mutation(),
        ],
    )
    .await?)
}
