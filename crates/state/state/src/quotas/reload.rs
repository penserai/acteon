//! Static quota replacement is one bounded, fenced publication. An oversized
//! replacement is rejected before writing; it is never split into partial commits.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::{
    CAS_ATTEMPTS, IndexSnapshot, QuotaMutationError, changing, policy_key, same_identity_scope,
    same_scope,
};
use crate::{
    BatchChange, BatchCondition, ConditionalMutation, KeyKind, PublicationRevision, StateError,
    StateKey, StateStore,
};
use acteon_core::{MAX_POLICIES_PER_BUCKET, QuotaPolicy};

pub const STATIC_SOURCE_LABEL_KEY: &str = "_source";
pub const STATIC_SOURCE_LABEL_VALUE: &str = "toml";

/// Canonical records, discovery indexes and this revision advance together.
/// Reading it before a catalog scan fences phantom insertions and deletions.
pub(super) async fn catalog_revision(
    store: &dyn StateStore,
) -> Result<PublicationRevision, StateError> {
    PublicationRevision::read(
        store,
        StateKey::new(
            "_system",
            "_global",
            KeyKind::Custom("quota_catalog_revision".into()),
            "v",
        ),
    )
    .await
}

fn is_static(policy: &QuotaPolicy) -> bool {
    policy
        .labels
        .get(STATIC_SOURCE_LABEL_KEY)
        .map(String::as_str)
        == Some(STATIC_SOURCE_LABEL_VALUE)
}

pub fn validate_static_manifest(policies: &[QuotaPolicy]) -> Result<(), QuotaMutationError> {
    let mut ids = HashSet::new();
    let mut scopes = HashSet::new();
    let mut buckets = HashMap::<_, usize>::new();
    for policy in policies {
        policy
            .validate_scope()
            .map_err(QuotaMutationError::Invalid)?;
        if policy.window.duration_seconds() > acteon_core::MAX_WINDOW_SECONDS {
            return Err(QuotaMutationError::Invalid(format!(
                "quota {} window exceeds the supported duration",
                policy.id
            )));
        }
        if !is_static(policy) {
            return Err(QuotaMutationError::Invalid(format!(
                "quota {} is not owned by static configuration",
                policy.id
            )));
        }
        if !ids.insert(&policy.id) {
            return Err(QuotaMutationError::Invalid(format!(
                "duplicate static quota ID: {}",
                policy.id
            )));
        }
        if !scopes.insert((
            &policy.namespace,
            &policy.tenant,
            &policy.provider,
            &policy.principal,
            policy.per_principal,
        )) {
            return Err(QuotaMutationError::Invalid(format!(
                "duplicate static quota enforcement scope for {}",
                policy.id
            )));
        }
        let count = buckets
            .entry((&policy.namespace, &policy.tenant))
            .or_default();
        *count += 1;
        if *count > MAX_POLICIES_PER_BUCKET {
            return Err(QuotaMutationError::Invalid(format!(
                "static quota bucket exceeds the {MAX_POLICIES_PER_BUCKET} policy cap"
            )));
        }
    }
    Ok(())
}

#[derive(Debug)]
pub struct StaticQuotaPublication {
    pub upserted: usize,
    pub deleted: usize,
}

struct Row {
    policy: QuotaPolicy,
    raw: String,
    version: u64,
}

struct Change {
    key: StateKey,
    observed: Option<(String, u64)>,
    replacement: Option<String>,
}

impl Change {
    fn mutation(&self) -> ConditionalMutation<'_> {
        ConditionalMutation {
            key: &self.key,
            condition: self
                .observed
                .as_ref()
                .map_or(BatchCondition::Absent, |(raw, version)| {
                    BatchCondition::Matches {
                        version: *version,
                        value: raw,
                    }
                }),
            change: self
                .replacement
                .as_deref()
                .map_or(BatchChange::Delete, BatchChange::Put),
        }
    }
}

struct CatalogSnapshot {
    rows: BTreeMap<String, Row>,
    indexes: BTreeMap<(String, String), IndexSnapshot>,
}

async fn canonical_snapshot(
    store: &dyn StateStore,
    desired: &[QuotaPolicy],
) -> Result<CatalogSnapshot, QuotaMutationError> {
    // An explicitly requested administration/reload traversal; dispatch never
    // scans this catalog. The publication revision guards the complete traversal.
    let entries = store
        .scan_keys("_system", "_quotas", KeyKind::Quota, None)
        .await?;
    // Capture affected index revisions before reading canonical values. Besides
    // the global phantom fence, this preserves writes from older atomic API
    // writers that advance bucket indexes but not the catalog revision.
    let mut scopes: BTreeSet<_> = desired
        .iter()
        .map(|policy| (policy.namespace.clone(), policy.tenant.clone()))
        .collect();
    for (_, raw) in &entries {
        if let Ok(policy) = serde_json::from_str::<QuotaPolicy>(raw)
            && is_static(&policy)
        {
            scopes.insert((policy.namespace, policy.tenant));
        }
    }
    let mut indexes = BTreeMap::new();
    for (namespace, tenant) in scopes {
        let index = IndexSnapshot::load(store, &namespace, &tenant).await?;
        indexes.insert((namespace, tenant), index);
    }
    let mut rows = BTreeMap::new();
    for (canonical, _) in entries {
        let Some(id) = canonical.strip_prefix("_system:_quotas:quota:") else {
            return Err(QuotaMutationError::Invalid(
                "quota scan returned a foreign key".into(),
            ));
        };
        if id.starts_with("idx:") {
            continue;
        }
        let Some((raw, version)) = store.get_versioned(&policy_key(id)).await? else {
            continue;
        };
        let policy: QuotaPolicy = serde_json::from_str(&raw)?;
        if policy.id != id {
            return Err(QuotaMutationError::Invalid(
                "quota canonical identity mismatch".into(),
            ));
        }
        policy
            .validate_scope()
            .map_err(QuotaMutationError::Invalid)?;
        rows.insert(
            id.into(),
            Row {
                policy,
                raw,
                version,
            },
        );
    }
    Ok(CatalogSnapshot { rows, indexes })
}

/// Atomically replace the static set while retaining API-managed policies.
/// A lost acknowledgement can mean the complete replacement committed. Retrying
/// the same manifest is safe: unchanged records retain timestamps and versions.
pub async fn publish_static_manifest(
    store: &dyn StateStore,
    desired: &[QuotaPolicy],
) -> Result<StaticQuotaPublication, QuotaMutationError> {
    validate_static_manifest(desired)?;
    for _ in 0..CAS_ATTEMPTS {
        let revision = catalog_revision(store).await?;
        let snapshot = canonical_snapshot(store, desired).await?;
        let (changes, deleted) = plan_publication(desired, &snapshot)?;
        if changes.len() + 1 > crate::batch::MAX_BATCH_KEYS {
            return Err(QuotaMutationError::Invalid(format!(
                "static quota replacement needs {} transaction keys; maximum is {} (changed policies, affected indexes and publication revision). Split large replacements into successive validated files; no changes were applied",
                changes.len() + 1,
                crate::batch::MAX_BATCH_KEYS,
            )));
        }
        // Even an unchanged manifest checks the revision. A concurrent writer
        // cannot make a no-op result acknowledge a superseded configuration.
        let mut batch: Vec<_> = changes.iter().map(Change::mutation).collect();
        batch.push(revision.mutation());
        let discovery = crate::catalog_index::prepare(store, &batch).await?;
        let keys = batch.len() + discovery.additional_keys();
        if keys > crate::batch::MAX_BATCH_KEYS {
            return Err(QuotaMutationError::Invalid(format!(
                "replacement needs {keys} transaction keys including scoped discovery; maximum is {}. Split large replacements into successive complete manifests; no changes were applied",
                crate::batch::MAX_BATCH_KEYS
            )));
        }
        if discovery.commit().await? {
            return Ok(StaticQuotaPublication {
                upserted: desired.len(),
                deleted,
            });
        }
    }
    Err(changing())
}

fn plan_publication(
    desired: &[QuotaPolicy],
    snapshot: &CatalogSnapshot,
) -> Result<(Vec<Change>, usize), QuotaMutationError> {
    let existing = &snapshot.rows;
    let mut final_policies: BTreeMap<_, _> = existing
        .iter()
        .filter(|(_, row)| !is_static(&row.policy))
        .map(|(id, row)| (id.clone(), row.policy.clone()))
        .collect();
    let mut scopes = BTreeSet::new();
    let mut changes = Vec::new();
    for policy in desired {
        let mut policy = policy.clone();
        let old = existing.get(&policy.id);
        if let Some(row) = old {
            if !is_static(&row.policy) || !same_identity_scope(&row.policy, &policy) {
                return Err(QuotaMutationError::Conflict(format!(
                    "quota policy {} is owned by another source or enforcement scope",
                    policy.id,
                )));
            }
            policy.created_at = row.policy.created_at;
            // Preserve timestamps on unchanged manifests, including retries
            // after lost acknowledgements. JSON value comparison ignores map order.
            let mut comparable = policy.clone();
            comparable.updated_at = row.policy.updated_at;
            if serde_json::to_value(&comparable)? == serde_json::to_value(&row.policy)? {
                policy.updated_at = row.policy.updated_at;
            }
        }
        if final_policies
            .values()
            .any(|candidate| same_scope(candidate, &policy))
        {
            return Err(QuotaMutationError::Conflict(format!(
                "quota policy scope conflicts with existing policy for {}",
                policy.id,
            )));
        }
        scopes.insert((policy.namespace.clone(), policy.tenant.clone()));
        let needs_write = match old {
            Some(row) => serde_json::to_value(&row.policy)? != serde_json::to_value(&policy)?,
            None => true,
        };
        if needs_write {
            changes.push(Change {
                key: policy_key(&policy.id),
                observed: old.map(|row| (row.raw.clone(), row.version)),
                replacement: Some(serde_json::to_string(&policy)?),
            });
        }
        final_policies.insert(policy.id.clone(), policy);
    }
    let mut deleted = 0;
    for (id, row) in existing {
        if is_static(&row.policy) && !final_policies.contains_key(id) {
            scopes.insert((row.policy.namespace.clone(), row.policy.tenant.clone()));
            changes.push(Change {
                key: policy_key(id),
                observed: Some((row.raw.clone(), row.version)),
                replacement: None,
            });
            deleted += 1;
        }
    }
    for (namespace, tenant) in scopes {
        let ids: Vec<_> = final_policies
            .values()
            .filter(|policy| policy.namespace == namespace && policy.tenant == tenant)
            .map(|policy| policy.id.clone())
            .collect();
        if ids.len() > MAX_POLICIES_PER_BUCKET {
            return Err(QuotaMutationError::Conflict(format!(
                "quota bucket ({namespace}, {tenant}) exceeds the {MAX_POLICIES_PER_BUCKET} policy cap"
            )));
        }
        let index = snapshot
            .indexes
            .get(&(namespace.clone(), tenant.clone()))
            .ok_or_else(changing)?;
        let payload = serde_json::to_string(&ids)?;
        let policy_changed = changes.iter().any(|change| {
            final_policies
                .get(&change.key.id)
                .or_else(|| existing.get(&change.key.id).map(|row| &row.policy))
                .is_some_and(|policy| policy.namespace == namespace && policy.tenant == tenant)
        });
        let mut existing_ids = index.ids.clone();
        existing_ids.sort();
        if policy_changed || index.blocked || existing_ids != ids {
            changes.push(Change {
                key: index.key.clone(),
                observed: index.observed.clone(),
                replacement: Some(payload),
            });
        }
    }
    Ok((changes, deleted))
}
