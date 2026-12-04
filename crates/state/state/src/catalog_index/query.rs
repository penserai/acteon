use super::mutation::condition;
use super::{hint_key, hint_kind, record_scope, source_key, system_tenant};
use crate::{
    BatchChange, BatchCondition, ConditionalMutation, KeyKind, StateError, StateKey, StateStore,
};
use acteon_core::TenantContext;
use futures::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use std::time::Duration;

const DEADLINE: Duration = Duration::from_secs(2);
const CURSOR_LIMIT: usize = 16_384;
// Each legacy row can require a canonical predicate plus a hint mutation.
const MIGRATION_PAGE: usize = (crate::batch::MAX_BATCH_KEYS - 1) / 2;

/// One bounded discovery page. An empty migration/filter page can continue.
#[derive(Debug)]
pub struct CatalogPage {
    pub entries: Vec<(String, String)>,
    pub next_cursor: Option<String>,
    pub examined: usize,
    pub index_migration: bool,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    version: u8,
    scope: TenantContext,
    kind: KeyKind,
    after: Option<String>,
}
#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Progress {
    after: Option<String>,
    complete: bool,
}

fn progress_key(kind: &KeyKind) -> StateKey {
    StateKey::new(
        "_system",
        "_catalog_discovery",
        KeyKind::Migration,
        format!("scoped_v1_{kind}"),
    )
}
fn encode(cursor: &Cursor) -> Result<String, StateError> {
    let raw =
        serde_json::to_string(cursor).map_err(|e| StateError::Serialization(e.to_string()))?;
    if raw.len() > CURSOR_LIMIT {
        return Err(StateError::Backend("catalog cursor is too long".into()));
    }
    Ok(raw)
}

/// Read at most one bounded candidate page with at most eight concurrent
/// canonical lookups. Legacy migration also uses one page and a fenced durable
/// checkpoint. Redis discovery is a work hint: `examined` reports its actual
/// count and `index_migration` marks the exception to the candidate limit.
/// This traversal is not a snapshot; start again to discover inserts before
/// an already-consumed cursor. Unsupported bounded stores fail explicitly.
pub async fn page(
    store: &dyn StateStore,
    scope: &TenantContext,
    kind: KeyKind,
    after: Option<&str>,
    limit: usize,
) -> Result<CatalogPage, StateError> {
    if !(1..=100).contains(&limit) || system_tenant(&kind).is_none() {
        return Err(StateError::Backend(
            "invalid catalog page kind or limit".into(),
        ));
    }
    if after.is_some_and(|cursor| cursor.len() > CURSOR_LIMIT) {
        return Err(StateError::Backend("catalog cursor is too long".into()));
    }
    let cursor = match after {
        Some(raw) => serde_json::from_str::<Cursor>(raw)
            .map_err(|_| StateError::Backend("invalid catalog cursor".into()))?,
        None => Cursor {
            version: 1,
            scope: scope.clone(),
            kind: kind.clone(),
            after: None,
        },
    };
    if cursor.version != 1 || cursor.scope != *scope || cursor.kind != kind {
        return Err(StateError::Backend(
            "catalog cursor belongs to another query".into(),
        ));
    }
    tokio::time::timeout(DEADLINE, page_inner(store, cursor, limit))
        .await
        .map_err(|_| StateError::Timeout(DEADLINE))?
}

async fn page_inner(
    store: &dyn StateStore,
    mut cursor: Cursor,
    limit: usize,
) -> Result<CatalogPage, StateError> {
    let key = progress_key(&cursor.kind);
    let observed = store.get_versioned(&key).await?;
    let progress: Progress = observed
        .as_ref()
        .map(|(raw, _)| serde_json::from_str(raw))
        .transpose()
        .map_err(|e| StateError::Serialization(e.to_string()))?
        .unwrap_or_default();
    if !progress.complete {
        return migrate(store, &cursor, limit, &key, observed.as_ref(), &progress).await;
    }
    let page = store
        .scan_keys_page_bounded(
            &cursor.scope.namespace,
            &cursor.scope.tenant,
            hint_kind(&cursor.kind),
            None,
            cursor.after.as_deref(),
            limit,
        )
        .await?;
    if page.entries.len() > limit {
        return Err(StateError::Backend(
            "catalog backend exceeded row budget".into(),
        ));
    }
    let rows = stream::iter(page.entries.into_iter().map(|(key, raw)| {
        let scope = &cursor.scope;
        let kind = &cursor.kind;
        async move {
            let source: StateKey =
                serde_json::from_str(&raw).map_err(|e| StateError::Serialization(e.to_string()))?;
            if source.kind != *kind
                || hint_key(scope, &source).canonical() != key
                || source_key(kind, &source.canonical()).as_ref() != Some(&source)
            {
                return Err(StateError::Backend("catalog hint identity mismatch".into()));
            }
            let Some(value) = store.get(&source).await? else {
                return Ok(None);
            };
            Ok((record_scope(&source, &value).as_ref() == Some(scope))
                .then(|| (source.canonical(), value)))
        }
    }))
    .buffered(8)
    .collect::<Vec<Result<Option<(String, String)>, StateError>>>()
    .await;
    let entries = rows
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .flatten()
        .collect();
    cursor.after = page.next_cursor;
    Ok(CatalogPage {
        entries,
        next_cursor: if cursor.after.is_some() {
            Some(encode(&cursor)?)
        } else {
            None
        },
        examined: page.examined,
        index_migration: page.index_migration,
    })
}

struct LegacyRow {
    source: StateKey,
    observed: (String, u64),
    hint: StateKey,
    prior: Option<(String, u64)>,
    value: String,
}
async fn migrate(
    store: &dyn StateStore,
    cursor: &Cursor,
    limit: usize,
    checkpoint: &StateKey,
    observed: Option<&(String, u64)>,
    progress: &Progress,
) -> Result<CatalogPage, StateError> {
    let page = store
        .scan_keys_page_bounded(
            "_system",
            system_tenant(&cursor.kind).expect("validated kind"),
            cursor.kind.clone(),
            None,
            progress.after.as_deref(),
            limit.min(MIGRATION_PAGE),
        )
        .await?;
    if page.entries.len() > limit.min(MIGRATION_PAGE) {
        return Err(StateError::Backend(
            "catalog migration exceeded row budget".into(),
        ));
    }
    let rows = stream::iter(page.entries.into_iter().map(|(canonical, _)| async move {
        let Some(source) = source_key(&cursor.kind, &canonical) else {
            return Err(StateError::Backend("foreign catalog migration row".into()));
        };
        let Some(observed) = store.get_versioned(&source).await? else {
            return Ok(None);
        };
        let Some(scope) = record_scope(&source, &observed.0) else {
            return Ok(None);
        };
        let hint = hint_key(&scope, &source);
        let prior = store.get_versioned(&hint).await?;
        let value =
            serde_json::to_string(&source).map_err(|e| StateError::Serialization(e.to_string()))?;
        Ok(Some(LegacyRow {
            source,
            observed,
            hint,
            prior,
            value,
        }))
    }))
    .buffered(8)
    .collect::<Vec<Result<Option<LegacyRow>, StateError>>>()
    .await;
    let rows: Vec<_> = rows
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .flatten()
        .collect();
    let next = serde_json::to_string(&Progress {
        complete: page.next_cursor.is_none(),
        after: page.next_cursor,
    })
    .map_err(|e| StateError::Serialization(e.to_string()))?;
    let mut batch = vec![ConditionalMutation {
        key: checkpoint,
        condition: condition(observed),
        change: BatchChange::Put(&next),
    }];
    for row in &rows {
        batch.push(ConditionalMutation {
            key: &row.source,
            condition: BatchCondition::Matches {
                version: row.observed.1,
                value: &row.observed.0,
            },
            change: BatchChange::Keep,
        });
        batch.push(ConditionalMutation {
            key: &row.hint,
            condition: condition(row.prior.as_ref()),
            change: BatchChange::Put(&row.value),
        });
    }
    // A competing page or canonical mutation leaves the old checkpoint intact.
    // The next call observes the winner; no unbounded retry loop is needed.
    store.conditional_batch(&batch).await?;
    Ok(CatalogPage {
        entries: vec![],
        next_cursor: Some(encode(cursor)?),
        examined: page.examined,
        index_migration: true,
    })
}
