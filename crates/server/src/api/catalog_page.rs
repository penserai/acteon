//! One bounded discovery page per request, including legacy migration.

use acteon_state::{KeyKind, StateError, StateStore, catalog_index};
use axum::{http::StatusCode, response::Response};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};

use super::schemas::ErrorResponse;
use crate::auth::identity::CallerIdentity;
use axum::{Json, response::IntoResponse};

const CURSOR_LIMIT: usize = 32_768;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    version: u8,
    binding: String,
    limit: usize,
    offset: usize,
    remaining_offset: usize,
    after: String,
}

pub(crate) struct CatalogQuery<'a> {
    pub kind: KeyKind,
    pub limit: usize,
    pub offset: usize,
    pub cursor: Option<&'a str>,
    pub filters: serde_json::Value,
}

pub(crate) struct CatalogPage<T> {
    pub entries: Vec<T>,
    pub next_cursor: Option<String>,
    pub examined: usize,
    pub index_migration: bool,
}

fn error_response(status: StatusCode, message: &str) -> Response {
    (
        status,
        Json(ErrorResponse {
            error: message.to_owned(),
        }),
    )
        .into_response()
}

fn invalid(message: &str) -> Response {
    error_response(StatusCode::BAD_REQUEST, message)
}

/// Decode catalog records after scoped discovery.
// Preserve Axum rejection responses, matching the scoped request extractors.
#[allow(clippy::result_large_err)]
pub(crate) async fn page<T: DeserializeOwned>(
    store: &dyn StateStore,
    identity: &CallerIdentity,
    params: CatalogQuery<'_>,
    include: impl Fn(&T) -> bool,
) -> Result<CatalogPage<T>, Response> {
    decoded_page(
        store,
        identity,
        params,
        Source::Catalog,
        |_, raw| serde_json::from_str(raw).map_err(|e| StateError::Serialization(e.to_string())),
        include,
    )
    .await
}

/// Read a native scoped key range, with the same authorization, continuation
/// and filtering budget as catalog discovery. No internal refill or full scan.
// Preserve Axum rejection responses, matching the scoped request extractors.
#[allow(clippy::result_large_err)]
pub(crate) async fn scoped_page<T>(
    store: &dyn StateStore,
    identity: &CallerIdentity,
    params: CatalogQuery<'_>,
    decode: impl Fn(&str, &str) -> Result<T, StateError>,
    include: impl Fn(&T) -> bool,
) -> Result<CatalogPage<T>, Response> {
    decoded_page(store, identity, params, Source::Scoped, decode, include).await
}

#[derive(Clone, Copy)]
enum Source {
    Catalog,
    Scoped,
}

async fn read_page(
    store: &dyn StateStore,
    identity: &CallerIdentity,
    params: &CatalogQuery<'_>,
    after: Option<&str>,
    source: Source,
) -> Result<catalog_index::CatalogPage, StateError> {
    match source {
        Source::Catalog => {
            catalog_index::page(
                store,
                &identity.scope,
                params.kind.clone(),
                after,
                params.limit,
            )
            .await
        }
        Source::Scoped => {
            let deadline = std::time::Duration::from_secs(2);
            let page = tokio::time::timeout(
                deadline,
                store.scan_keys_page_bounded(
                    &identity.scope.namespace,
                    &identity.scope.tenant,
                    params.kind.clone(),
                    None,
                    after,
                    params.limit,
                ),
            )
            .await
            .map_err(|_| StateError::Timeout(deadline))??;
            if page.entries.len() > params.limit {
                return Err(StateError::Backend(
                    "scoped backend exceeded row budget".into(),
                ));
            }
            Ok(catalog_index::CatalogPage {
                entries: page.entries,
                next_cursor: page.next_cursor,
                examined: page.examined,
                index_migration: page.index_migration,
            })
        }
    }
}

// HTTP rejections are returned directly, as in the scoped request extractors.
#[allow(clippy::result_large_err)]
async fn decoded_page<T>(
    store: &dyn StateStore,
    identity: &CallerIdentity,
    params: CatalogQuery<'_>,
    source: Source,
    decode: impl Fn(&str, &str) -> Result<T, StateError>,
    include: impl Fn(&T) -> bool,
) -> Result<CatalogPage<T>, Response> {
    if !(1..=100).contains(&params.limit) {
        return Err(invalid("limit must be between 1 and 100"));
    }
    if !identity.can_manage_scope(&identity.scope.tenant, &identity.scope.namespace) {
        return Err(error_response(
            StatusCode::FORBIDDEN,
            "no grant covers the credential scope",
        ));
    }
    // A cursor is continuation, never authorization. Recheck current grants on
    // every request and bind continuation to the authenticated query context.
    let mut context = serde_json::json!([
        format!("{}-list-v1", params.kind),
        identity.scope,
        identity.id,
        identity.principal,
        identity.auth_method,
        identity.role,
        identity.grants
    ]);
    // Preserve existing retention cursors (no filters), while binding all
    // filtering choices and catalog kinds for other list operations.
    if !params.filters.is_null() {
        context
            .as_array_mut()
            .expect("context is an array")
            .push(params.filters.clone());
    }
    let binding = format!("{:x}", Sha256::digest(context.to_string()));
    let mut cursor = match params.cursor {
        Some(raw) => {
            if raw.len() > CURSOR_LIMIT {
                return Err(invalid("catalog cursor is too long"));
            }
            let cursor: Cursor =
                serde_json::from_str(raw).map_err(|_| invalid("invalid catalog cursor"))?;
            if cursor.version != 1
                || cursor.binding != binding
                || cursor.limit != params.limit
                || cursor.offset != params.offset
                || cursor.remaining_offset > cursor.offset
            {
                return Err(invalid("catalog cursor belongs to another query"));
            }
            cursor
        }
        None => Cursor {
            version: 1,
            binding,
            limit: params.limit,
            offset: params.offset,
            remaining_offset: params.offset,
            after: String::new(),
        },
    };
    let page = read_page(
        store,
        identity,
        &params,
        params.cursor.map(|_| cursor.after.as_str()),
        source,
    )
    .await
    .map_err(|error| match &error {
        StateError::Backend(message) if message.contains("cursor") => invalid(message),
        _ => error_response(StatusCode::SERVICE_UNAVAILABLE, &error.to_string()),
    })?;
    let mut entries = Vec::new();
    for (key, raw) in page.entries {
        let record = decode(&key, &raw)
            .map_err(|error| error_response(StatusCode::SERVICE_UNAVAILABLE, &error.to_string()))?;
        if !include(&record) {
            continue;
        }
        if cursor.remaining_offset > 0 {
            cursor.remaining_offset -= 1;
        } else {
            entries.push(record);
        }
    }
    let next_cursor = page.next_cursor.map(|after| {
        cursor.after = after;
        serde_json::to_string(&cursor).expect("cursor contains only strings and integers")
    });
    if next_cursor
        .as_ref()
        .is_some_and(|raw| raw.len() > CURSOR_LIMIT)
    {
        return Err(error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "catalog continuation exceeds cursor budget",
        ));
    }
    Ok(CatalogPage {
        entries,
        next_cursor,
        examined: page.examined,
        index_migration: page.index_migration,
    })
}
