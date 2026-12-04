//! Quota canonical records and per-scope discovery commit together. Readers
//! retain compatibility with legacy bare-ID indexes. Oversized legacy buckets
//! carry a durable blocked marker until a bounded canonical audit repairs them.

use acteon_core::{MAX_POLICIES_PER_BUCKET, QuotaPolicy};

use crate::{
    BatchChange, BatchCondition, ConditionalMutation, KeyKind, StateError, StateKey, StateStore,
};

const CAS_ATTEMPTS: usize = 8;
const BLOCKED_FORMAT: &str = "acteon.quota-index.blocked.v1";

mod repair;
pub use repair::QuotaRepairProgress;
mod reload;
pub use reload::{
    STATIC_SOURCE_LABEL_KEY, STATIC_SOURCE_LABEL_VALUE, StaticQuotaPublication,
    publish_static_manifest, validate_static_manifest,
};

#[derive(Debug, thiserror::Error)]
pub enum QuotaMutationError {
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Store(#[from] StateError),
}

impl From<serde_json::Error> for QuotaMutationError {
    fn from(error: serde_json::Error) -> Self {
        Self::Invalid(error.to_string())
    }
}

#[must_use]
pub fn policy_key(id: &str) -> StateKey {
    StateKey::new("_system", "_quotas", KeyKind::Quota, id)
}

#[must_use]
pub fn index_key(namespace: &str, tenant: &str) -> StateKey {
    StateKey::new(
        "_system",
        "_quotas",
        KeyKind::Quota,
        format!("idx:{namespace}:{tenant}"),
    )
}

pub fn decode_index(raw: &str) -> Result<Vec<String>, QuotaMutationError> {
    if raw.trim_start().starts_with('{') {
        let blocked: BlockedIndex = serde_json::from_str(raw)?;
        if blocked.format == BLOCKED_FORMAT {
            return Err(QuotaMutationError::Invalid(
                "quota bucket is blocked pending canonical repair".into(),
            ));
        }
        return Err(QuotaMutationError::Invalid(
            "unknown quota index format".into(),
        ));
    }
    let ids = decode_ids(raw)?;
    if ids.len() > MAX_POLICIES_PER_BUCKET {
        return Err(QuotaMutationError::Invalid(
            "quota discovery index exceeds the per-scope policy cap".into(),
        ));
    }
    Ok(ids)
}

fn decode_ids(raw: &str) -> Result<Vec<String>, QuotaMutationError> {
    let ids = match serde_json::from_str::<Vec<String>>(raw) {
        Ok(ids) => ids,
        Err(_)
            if !raw.is_empty()
                && raw.len() <= 128
                && raw
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')) =>
        {
            vec![raw.to_owned()]
        }
        Err(error) => return Err(error.into()),
    };
    Ok(ids)
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct BlockedIndex {
    format: String,
    namespace: String,
    tenant: String,
    ids: Vec<String>,
}

pub async fn load(
    store: &dyn StateStore,
    id: &str,
) -> Result<Option<QuotaPolicy>, QuotaMutationError> {
    let Some(raw) = store.get(&policy_key(id)).await? else {
        return Ok(None);
    };
    let policy: QuotaPolicy = serde_json::from_str(&raw)?;
    if policy.id != id {
        return Err(QuotaMutationError::Invalid(
            "quota canonical identity mismatch".into(),
        ));
    }
    Ok(Some(policy))
}

pub async fn read_index(
    store: &dyn StateStore,
    key: &StateKey,
) -> Result<Vec<String>, QuotaMutationError> {
    match store.get(key).await? {
        Some(raw) => decode_index(&raw),
        None => Ok(vec![]),
    }
}

/// Read one bounded policy bucket at a stable index revision. Every atomic
/// writer advances that revision, including content-only policy updates.
pub async fn load_scope(
    store: &dyn StateStore,
    namespace: &str,
    tenant: &str,
) -> Result<Vec<QuotaPolicy>, QuotaMutationError> {
    for _ in 0..CAS_ATTEMPTS {
        let index = IndexSnapshot::load(store, namespace, tenant).await?;
        if index.blocked {
            return Err(QuotaMutationError::Invalid(
                "quota bucket is blocked pending canonical repair".into(),
            ));
        }
        let loaded = futures::future::join_all(index.ids.iter().map(|id| load(store, id))).await;
        if store.get_versioned(&index.key).await? != index.observed {
            continue;
        }
        let mut policies = Vec::with_capacity(index.ids.len());
        for policy in loaded {
            let Some(policy) = policy? else {
                continue;
            };
            policy
                .validate_scope()
                .map_err(QuotaMutationError::Invalid)?;
            if policy.namespace != namespace || policy.tenant != tenant {
                return Err(QuotaMutationError::Invalid(
                    "quota index references a different authority scope".into(),
                ));
            }
            if !policies
                .iter()
                .any(|existing: &QuotaPolicy| existing.id == policy.id)
            {
                policies.push(policy);
            }
        }
        return Ok(policies);
    }
    Err(changing())
}

struct IndexSnapshot {
    key: StateKey,
    observed: Option<(String, u64)>,
    ids: Vec<String>,
    namespace: String,
    tenant: String,
    blocked: bool,
}

impl IndexSnapshot {
    async fn load(
        store: &dyn StateStore,
        namespace: &str,
        tenant: &str,
    ) -> Result<Self, QuotaMutationError> {
        let key = index_key(namespace, tenant);
        let observed = store.get_versioned(&key).await?;
        let (mut ids, mut blocked) = match observed.as_ref().map(|(raw, _)| raw.as_str()) {
            Some(raw) if raw.trim_start().starts_with('{') => {
                let document: BlockedIndex = serde_json::from_str(raw)?;
                if document.format != BLOCKED_FORMAT
                    || document.namespace != namespace
                    || document.tenant != tenant
                {
                    return Err(QuotaMutationError::Invalid(
                        "quota index identity/format mismatch".into(),
                    ));
                }
                (document.ids, true)
            }
            Some(raw) => (decode_ids(raw)?, false),
            None => (vec![], false),
        };
        if ids.len() > MAX_POLICIES_PER_BUCKET {
            blocked = true;
            ids.truncate(MAX_POLICIES_PER_BUCKET);
        }
        Ok(Self {
            key,
            observed,
            ids,
            namespace: namespace.into(),
            tenant: tenant.into(),
            blocked,
        })
    }

    fn payload(&self, ids: Vec<String>) -> Result<String, QuotaMutationError> {
        Ok(if self.blocked {
            serde_json::to_string(&BlockedIndex {
                format: BLOCKED_FORMAT.into(),
                namespace: self.namespace.clone(),
                tenant: self.tenant.clone(),
                ids,
            })?
        } else {
            serde_json::to_string(&ids)?
        })
    }

    fn condition(&self) -> BatchCondition<'_> {
        self.observed
            .as_ref()
            .map_or(BatchCondition::Absent, |(value, version)| {
                BatchCondition::Matches {
                    version: *version,
                    value,
                }
            })
    }
}

fn same_scope(a: &QuotaPolicy, b: &QuotaPolicy) -> bool {
    a.namespace == b.namespace
        && a.tenant == b.tenant
        && a.provider == b.provider
        && a.principal == b.principal
        && a.per_principal == b.per_principal
}

fn same_identity_scope(a: &QuotaPolicy, b: &QuotaPolicy) -> bool {
    a.id == b.id
        && a.namespace == b.namespace
        && a.tenant == b.tenant
        && a.provider == b.provider
        && a.principal == b.principal
}

async fn planned_index(
    store: &dyn StateStore,
    policy: &QuotaPolicy,
) -> Result<(IndexSnapshot, String), QuotaMutationError> {
    let index = IndexSnapshot::load(store, &policy.namespace, &policy.tenant).await?;
    if index.blocked {
        return Err(QuotaMutationError::Conflict("quota bucket is blocked pending canonical repair; delete excess policies before retrying".into()));
    }
    let mut ids = Vec::with_capacity(index.ids.len() + 1);
    for id in &index.ids {
        if id == &policy.id || ids.contains(id) {
            continue;
        }
        let Some(candidate) = load(store, id).await? else {
            continue;
        };
        if candidate.namespace != policy.namespace || candidate.tenant != policy.tenant {
            continue;
        }
        if same_scope(&candidate, policy) {
            return Err(QuotaMutationError::Conflict(format!(
                "quota policy scope conflicts with existing policy {id}"
            )));
        }
        ids.push(id.clone());
    }
    if ids.len() >= MAX_POLICIES_PER_BUCKET {
        return Err(QuotaMutationError::Conflict(format!(
            "quota bucket (namespace={}, tenant={}) already holds {} policies — cap is {MAX_POLICIES_PER_BUCKET}",
            policy.namespace,
            policy.tenant,
            ids.len()
        )));
    }
    ids.push(policy.id.clone());
    Ok((index, serde_json::to_string(&ids)?))
}

pub async fn create(
    store: &dyn StateStore,
    policy: &QuotaPolicy,
) -> Result<(), QuotaMutationError> {
    policy
        .validate_scope()
        .map_err(QuotaMutationError::Invalid)?;
    let key = policy_key(&policy.id);
    let raw = serde_json::to_string(policy)?;
    for _ in 0..CAS_ATTEMPTS {
        let revision = reload::catalog_revision(store).await?;
        if store.get(&key).await?.is_some() {
            return Err(QuotaMutationError::Conflict(format!(
                "quota policy ID already exists: {}",
                policy.id
            )));
        }
        let (index, payload) = planned_index(store, policy).await?;
        if crate::catalog_index::commit(
            store,
            &[
                ConditionalMutation {
                    key: &key,
                    condition: BatchCondition::Absent,
                    change: BatchChange::Put(&raw),
                },
                ConditionalMutation {
                    key: &index.key,
                    condition: index.condition(),
                    change: BatchChange::Put(&payload),
                },
                revision.mutation(),
            ],
        )
        .await?
        {
            return Ok(());
        }
    }
    Err(changing())
}

/// Commit a patch against the exact authorized incarnation and index snapshot.
/// False means the caller must reload and reauthorize before replaying its patch.
pub async fn replace_observed(
    store: &dyn StateStore,
    policy: &QuotaPolicy,
    raw: &str,
    version: u64,
) -> Result<bool, QuotaMutationError> {
    policy
        .validate_scope()
        .map_err(QuotaMutationError::Invalid)?;
    let existing: QuotaPolicy = serde_json::from_str(raw)?;
    if !same_identity_scope(&existing, policy) {
        return Err(QuotaMutationError::Conflict(format!(
            "quota policy {} cannot change its enforcement scope",
            policy.id
        )));
    }
    let key = policy_key(&policy.id);
    let replacement = serde_json::to_string(policy)?;
    let revision = reload::catalog_revision(store).await?;
    let (index, payload) = planned_index(store, policy).await?;
    // Always advance the index version, even when membership is unchanged.
    // This also gives readers a revision fence covering policy content updates.
    Ok(crate::catalog_index::commit(
        store,
        &[
            ConditionalMutation {
                key: &key,
                condition: BatchCondition::Matches {
                    version,
                    value: raw,
                },
                change: BatchChange::Put(&replacement),
            },
            ConditionalMutation {
                key: &index.key,
                condition: index.condition(),
                change: BatchChange::Put(&payload),
            },
            revision.mutation(),
        ],
    )
    .await?)
}

pub async fn upsert(
    store: &dyn StateStore,
    policy: &QuotaPolicy,
) -> Result<(), QuotaMutationError> {
    for _ in 0..CAS_ATTEMPTS {
        if let Some((raw, version)) = store.get_versioned(&policy_key(&policy.id)).await? {
            let existing: QuotaPolicy = serde_json::from_str(&raw)?;
            if !same_scope(&existing, policy) {
                return Err(QuotaMutationError::Conflict(format!(
                    "quota policy {} cannot change its enforcement scope",
                    policy.id
                )));
            }
            if replace_observed(store, policy, &raw, version).await? {
                return Ok(());
            }
        } else {
            match create(store, policy).await {
                Ok(()) => return Ok(()),
                Err(QuotaMutationError::Conflict(_))
                    if store.get(&policy_key(&policy.id)).await?.is_some() => {}
                Err(error) => return Err(error),
            }
        }
    }
    Err(changing())
}

/// Delete a policy and its discovery membership in one value-fenced commit.
/// Empty indexes remain versioned, avoiding an index deletion/recreation ABA.
pub async fn delete_canonical(
    store: &dyn StateStore,
    id: &str,
    expected_namespace: &str,
    expected_tenant: &str,
    required_label: Option<(&str, &str)>,
) -> Result<Option<QuotaPolicy>, QuotaMutationError> {
    let key = policy_key(id);
    for _ in 0..CAS_ATTEMPTS {
        let revision = reload::catalog_revision(store).await?;
        let Some((raw, version)) = store.get_versioned(&key).await? else {
            return Ok(None);
        };
        let policy: QuotaPolicy = serde_json::from_str(&raw)?;
        if policy.id != id
            || policy.namespace != expected_namespace
            || policy.tenant != expected_tenant
        {
            return Err(QuotaMutationError::Conflict(format!(
                "quota policy {id} was recreated in a different authority scope"
            )));
        }
        if let Some((label, expected_value)) = required_label
            && policy.labels.get(label).map(String::as_str) != Some(expected_value)
        {
            return Err(QuotaMutationError::Conflict(format!(
                "quota policy {id} is no longer owned by static configuration"
            )));
        }
        let index = IndexSnapshot::load(store, &policy.namespace, &policy.tenant).await?;
        let ids: Vec<_> = index
            .ids
            .iter()
            .filter(|candidate| *candidate != id)
            .cloned()
            .collect();
        let payload = index.payload(ids)?;
        if crate::catalog_index::commit(
            store,
            &[
                ConditionalMutation {
                    key: &key,
                    condition: BatchCondition::Matches {
                        version,
                        value: &raw,
                    },
                    change: BatchChange::Delete,
                },
                ConditionalMutation {
                    key: &index.key,
                    condition: index.condition(),
                    change: BatchChange::Put(&payload),
                },
                revision.mutation(),
            ],
        )
        .await?
        {
            return Ok(Some(policy));
        }
    }
    Err(changing())
}

fn changing() -> QuotaMutationError {
    QuotaMutationError::Conflict(
        "quota policy/index is changing too quickly; retry the request".into(),
    )
}
