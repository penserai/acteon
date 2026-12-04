use std::time::Duration;

use acteon_core::{RetentionPolicy, TenantContext};

use super::{RetentionError, revision_key};
use crate::{
    BatchChange, BatchCondition, ConditionalMutation, KeyKind, StateError, StateKey, StateStore,
    catalog_index,
};

const DEADLINE: Duration = Duration::from_secs(2);
const PAGE_LIMIT: usize = 32;

/// Read authoritative canonical policies through scoped discovery. The retained
/// scope revision fences deletion/recreation and concurrent policy changes.
/// Each attempt reads at most two bounded pages of 32 candidates, and the
/// entire operation has a two-second deadline. Unfinished migration, dangling
/// hints and duplicate legacy policies fail explicitly instead of implying no
/// policy. All replicas must use revisioned writers before relying on the fence.
pub async fn load_scope(
    store: &dyn StateStore,
    namespace: &str,
    tenant: &str,
) -> Result<Option<RetentionPolicy>, RetentionError> {
    tokio::time::timeout(DEADLINE, read_scope(store, namespace, tenant))
        .await
        .map_err(|_| StateError::Timeout(DEADLINE))?
}

async fn read_scope(
    store: &dyn StateStore,
    namespace: &str,
    tenant: &str,
) -> Result<Option<RetentionPolicy>, RetentionError> {
    let key = revision_key(namespace, tenant);
    let scope = TenantContext::new(namespace, tenant);
    for _ in 0..2 {
        let before = store.get_versioned(&key).await?;
        if let Some((raw, _)) = &before {
            raw.parse::<i64>()
                .ok()
                .filter(|value| *value >= 0)
                .ok_or_else(|| {
                    StateError::Serialization("invalid retention scope revision".into())
                })?;
        }
        let mut loaded = None;
        for _ in 0..2 {
            let page = discovery_page(store, &scope).await?;
            if page.index_migration {
                continue;
            }
            if page.next_cursor.is_some()
                || page.entries.len() > 1
                || (page.entries.is_empty() && page.examined > 0)
            {
                return Err(RetentionError::Conflict(
                    "retention scope is incomplete or has duplicate policies".into(),
                ));
            }
            loaded = Some(
                page.entries
                    .into_iter()
                    .next()
                    .map(|(_, raw)| {
                        serde_json::from_str::<RetentionPolicy>(&raw)
                            .map_err(|error| StateError::Serialization(error.to_string()))
                    })
                    .transpose()?,
            );
            break;
        }
        let after = store.get_versioned(&key).await?;
        if before != after {
            continue;
        }
        return loaded.ok_or_else(|| {
            RetentionError::Conflict(
                "retention discovery migration is incomplete; retry after progress".into(),
            )
        });
    }
    Err(RetentionError::Conflict(
        "retention policy changed repeatedly during scope lookup".into(),
    ))
}

/// Internal consumers have no external cursor to return. Retain only migration
/// continuation, never a normal row cursor that could skip a duplicate policy.
async fn discovery_page(
    store: &dyn StateStore,
    scope: &TenantContext,
) -> Result<catalog_index::CatalogPage, RetentionError> {
    let key = StateKey::new(
        "_system",
        "_retention",
        KeyKind::Migration,
        format!(
            "read_scope_v1:{}",
            serde_json::to_string(scope)
                .map_err(|error| StateError::Serialization(error.to_string()))?
        ),
    );
    let observed = store.get_versioned(&key).await?;
    let page = catalog_index::page(
        store,
        scope,
        KeyKind::Retention,
        observed.as_ref().map(|(cursor, _)| cursor.as_str()),
        PAGE_LIMIT,
    )
    .await?;
    if page.index_migration {
        let next = page
            .next_cursor
            .as_deref()
            .ok_or_else(|| StateError::Backend("retention migration has no continuation".into()))?;
        let condition = observed
            .as_ref()
            .map_or(BatchCondition::Absent, |(raw, version)| {
                BatchCondition::Matches {
                    version: *version,
                    value: raw,
                }
            });
        if !store
            .conditional_batch(&[ConditionalMutation {
                key: &key,
                condition,
                change: BatchChange::Put(next),
            }])
            .await?
        {
            return Err(RetentionError::Conflict(
                "retention migration checkpoint changed; retry".into(),
            ));
        }
    } else if let Some((raw, version)) = observed {
        store.compare_and_delete_value(&key, version, &raw).await?;
    }
    Ok(page)
}
