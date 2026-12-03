//! Canonical quota persistence and secondary-index mutations.

use acteon_core::{MAX_POLICIES_PER_BUCKET, QuotaPolicy};
use acteon_state::{CasResult, KeyKind, StateKey, StateStore};

const STORE_NAMESPACE: &str = "_system";
const STORE_TENANT: &str = "_quotas";
const CAS_ATTEMPTS: usize = 8;

#[derive(Debug, thiserror::Error)]
pub(crate) enum QuotaMutationError {
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Internal(String),
}

pub(crate) fn policy_key(id: &str) -> StateKey {
    StateKey::new(STORE_NAMESPACE, STORE_TENANT, KeyKind::Quota, id)
}

pub(crate) fn index_key(namespace: &str, tenant: &str) -> StateKey {
    StateKey::new(
        STORE_NAMESPACE,
        STORE_TENANT,
        KeyKind::Quota,
        format!("idx:{namespace}:{tenant}"),
    )
}

fn decode_index(raw: &str) -> Vec<String> {
    serde_json::from_str(raw).unwrap_or_else(|_| vec![raw.to_owned()])
}

pub(crate) async fn load(
    store: &dyn StateStore,
    id: &str,
) -> Result<Option<QuotaPolicy>, QuotaMutationError> {
    let Some(raw) = store
        .get(&policy_key(id))
        .await
        .map_err(|error| QuotaMutationError::Internal(error.to_string()))?
    else {
        return Ok(None);
    };
    serde_json::from_str(&raw)
        .map(Some)
        .map_err(|error| QuotaMutationError::Internal(error.to_string()))
}

pub(crate) async fn read_index(
    store: &dyn StateStore,
    key: &StateKey,
) -> Result<Vec<String>, QuotaMutationError> {
    store
        .get(key)
        .await
        .map_err(|error| QuotaMutationError::Internal(error.to_string()))
        .map(|raw| raw.map_or_else(Vec::new, |raw| decode_index(&raw)))
}

/// Ensure a policy ID is indexed, pruning missing rows and preserving concurrent
/// index writers. Returns true when this call added the ID.
async fn ensure_indexed(
    store: &dyn StateStore,
    policy: &QuotaPolicy,
) -> Result<bool, QuotaMutationError> {
    let key = index_key(&policy.namespace, &policy.tenant);
    for _ in 0..CAS_ATTEMPTS {
        let versioned = store
            .get_versioned(&key)
            .await
            .map_err(|error| QuotaMutationError::Internal(error.to_string()))?;
        let (raw, version, ids) = match versioned {
            Some((raw, version)) => {
                let ids = decode_index(&raw);
                (Some(raw), Some(version), ids)
            }
            None => (None, None, Vec::new()),
        };
        let mut found = false;
        let mut live_ids = Vec::with_capacity(ids.len() + 1);
        for candidate_id in ids {
            if candidate_id == policy.id {
                found = true;
                live_ids.push(candidate_id);
                continue;
            }
            let Some(candidate) = load(store, &candidate_id).await? else {
                continue;
            };
            if candidate.provider == policy.provider
                && candidate.principal == policy.principal
                && candidate.per_principal == policy.per_principal
            {
                return Err(QuotaMutationError::Conflict(format!(
                    "quota policy scope conflicts with existing policy {candidate_id}"
                )));
            }
            live_ids.push(candidate_id);
        }
        if !found {
            if live_ids.len() >= MAX_POLICIES_PER_BUCKET {
                return Err(QuotaMutationError::Conflict(format!(
                    "quota bucket (namespace={}, tenant={}) already holds {} policies — cap is {MAX_POLICIES_PER_BUCKET}",
                    policy.namespace,
                    policy.tenant,
                    live_ids.len()
                )));
            }
            live_ids.push(policy.id.clone());
        }
        let payload = serde_json::to_string(&live_ids)
            .map_err(|error| QuotaMutationError::Internal(error.to_string()))?;
        if raw.as_deref() == Some(payload.as_str()) {
            return Ok(false);
        }
        let committed = match version {
            Some(version) => matches!(
                store
                    .compare_and_swap(&key, version, &payload, None)
                    .await
                    .map_err(|error| QuotaMutationError::Internal(error.to_string()))?,
                CasResult::Ok
            ),
            None => store
                .check_and_set(&key, &payload, None)
                .await
                .map_err(|error| QuotaMutationError::Internal(error.to_string()))?,
        };
        if committed {
            return Ok(!found);
        }
    }
    Err(QuotaMutationError::Conflict(
        "quota index is changing too quickly; retry the request".to_owned(),
    ))
}

pub(crate) async fn remove_indexed(
    store: &dyn StateStore,
    namespace: &str,
    tenant: &str,
    policy_id: &str,
) -> Result<(), QuotaMutationError> {
    let key = index_key(namespace, tenant);
    for _ in 0..CAS_ATTEMPTS {
        let Some((raw, version)) = store
            .get_versioned(&key)
            .await
            .map_err(|error| QuotaMutationError::Internal(error.to_string()))?
        else {
            return Ok(());
        };
        let mut ids = decode_index(&raw);
        let original_len = ids.len();
        ids.retain(|candidate| candidate != policy_id);
        if ids.len() == original_len {
            return Ok(());
        }
        let committed = if ids.is_empty() {
            store
                .compare_and_delete(&key, version)
                .await
                .map_err(|error| QuotaMutationError::Internal(error.to_string()))?
        } else {
            let payload = serde_json::to_string(&ids)
                .map_err(|error| QuotaMutationError::Internal(error.to_string()))?;
            matches!(
                store
                    .compare_and_swap(&key, version, &payload, None)
                    .await
                    .map_err(|error| QuotaMutationError::Internal(error.to_string()))?,
                CasResult::Ok
            )
        };
        if committed {
            return Ok(());
        }
    }
    Err(QuotaMutationError::Conflict(
        "quota index is changing too quickly; retry the request".to_owned(),
    ))
}

/// Delete a canonical policy with an authority and value fence.
///
/// The namespace/tenant check prevents a caller that authorized an earlier
/// incarnation of an ID from deleting a policy recreated in another scope.
/// Static reconciliation can additionally require its ownership label so it
/// never removes an API-managed replacement. The returned policy is the exact
/// row deleted and supplies the correct scope for runtime cleanup;
/// secondary-index cleanup is part of this operation.
pub(crate) async fn delete_canonical(
    store: &dyn StateStore,
    id: &str,
    expected_namespace: &str,
    expected_tenant: &str,
    required_label: Option<(&str, &str)>,
) -> Result<Option<QuotaPolicy>, QuotaMutationError> {
    let key = policy_key(id);
    for _ in 0..CAS_ATTEMPTS {
        let Some((raw, version)) = store
            .get_versioned(&key)
            .await
            .map_err(|error| QuotaMutationError::Internal(error.to_string()))?
        else {
            return Ok(None);
        };
        let policy: QuotaPolicy = serde_json::from_str(&raw)
            .map_err(|error| QuotaMutationError::Internal(error.to_string()))?;
        if policy.namespace != expected_namespace || policy.tenant != expected_tenant {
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
        // Remove the old incarnation from the secondary index before deleting
        // its canonical row. A creator cannot claim the same ID while this row
        // still exists. Once the value-fenced delete wins, a later creator owns
        // all subsequent index writes and no stale cleanup follows it.
        remove_indexed(store, &policy.namespace, &policy.tenant, id).await?;
        if store
            .compare_and_delete_value(&key, version, &raw)
            .await
            .map_err(|error| QuotaMutationError::Internal(error.to_string()))?
        {
            return Ok(Some(policy));
        }

        // The row changed or another deleter won after index removal. Restore
        // the live incarnation before retrying/returning so it cannot be
        // stranded outside the tenant index.
        let Some(current) = load(store, id).await? else {
            return Ok(None);
        };
        ensure_indexed(store, &current).await?;
    }
    Err(QuotaMutationError::Conflict(
        "quota policy is changing too quickly; retry the request".to_owned(),
    ))
}

pub(crate) async fn create(
    store: &dyn StateStore,
    policy: &QuotaPolicy,
) -> Result<(), QuotaMutationError> {
    policy
        .validate_scope()
        .map_err(QuotaMutationError::Invalid)?;
    let raw = serde_json::to_string(policy)
        .map_err(|error| QuotaMutationError::Internal(error.to_string()))?;
    match store
        .check_and_set(&policy_key(&policy.id), &raw, None)
        .await
    {
        Ok(true) => match ensure_indexed(store, policy).await {
            Ok(_) => Ok(()),
            Err(error) => {
                if let Ok(Some((current, version))) =
                    store.get_versioned(&policy_key(&policy.id)).await
                    && current == raw
                {
                    let _ = store
                        .compare_and_delete_value(&policy_key(&policy.id), version, &raw)
                        .await;
                }
                Err(error)
            }
        },
        Ok(false) => Err(QuotaMutationError::Conflict(format!(
            "quota policy ID already exists: {}",
            policy.id
        ))),
        Err(error) => Err(QuotaMutationError::Internal(error.to_string())),
    }
}

pub(crate) async fn upsert(
    store: &dyn StateStore,
    policy: &QuotaPolicy,
) -> Result<(), QuotaMutationError> {
    policy
        .validate_scope()
        .map_err(QuotaMutationError::Invalid)?;
    let key = policy_key(&policy.id);
    let raw = serde_json::to_string(policy)
        .map_err(|error| QuotaMutationError::Internal(error.to_string()))?;
    for _ in 0..CAS_ATTEMPTS {
        let Some((existing_raw, version)) = store
            .get_versioned(&key)
            .await
            .map_err(|error| QuotaMutationError::Internal(error.to_string()))?
        else {
            match create(store, policy).await {
                Ok(()) => return Ok(()),
                Err(error @ QuotaMutationError::Conflict(_)) => {
                    if store
                        .get_versioned(&key)
                        .await
                        .map_err(|store_error| {
                            QuotaMutationError::Internal(store_error.to_string())
                        })?
                        .is_some()
                    {
                        continue;
                    }
                    return Err(error);
                }
                Err(error) => return Err(error),
            }
        };
        let existing: QuotaPolicy = serde_json::from_str(&existing_raw)
            .map_err(|error| QuotaMutationError::Internal(error.to_string()))?;
        if existing.namespace != policy.namespace
            || existing.tenant != policy.tenant
            || existing.provider != policy.provider
            || existing.principal != policy.principal
            || existing.per_principal != policy.per_principal
        {
            return Err(QuotaMutationError::Conflict(format!(
                "quota policy {} cannot change its enforcement scope",
                policy.id
            )));
        }
        ensure_indexed(store, policy).await?;
        if matches!(
            store
                .compare_and_swap(&key, version, &raw, None)
                .await
                .map_err(|error| QuotaMutationError::Internal(error.to_string()))?,
            CasResult::Ok
        ) {
            return Ok(());
        }
    }
    Err(QuotaMutationError::Conflict(
        "quota policy is changing too quickly; retry the request".to_owned(),
    ))
}
