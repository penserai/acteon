//! One bounded discovery page per request, including legacy migration.

use acteon_core::RetentionPolicy;
use acteon_state::{KeyKind, StateError, StateStore, catalog_index};
use axum::{http::StatusCode, response::Response};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{ListRetentionParams, ListRetentionResponse, error_response, policy_to_response};
use crate::auth::identity::CallerIdentity;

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

fn invalid(message: &str) -> Response {
    error_response(StatusCode::BAD_REQUEST, message)
}

// HTTP rejections are returned directly, as in the scoped request extractors.
#[allow(clippy::result_large_err)]
pub(super) async fn page(
    store: &dyn StateStore,
    identity: &CallerIdentity,
    params: &ListRetentionParams,
) -> Result<ListRetentionResponse, Response> {
    if !(1..=100).contains(&params.limit) {
        return Err(invalid("limit must be between 1 and 100"));
    }
    if !identity.can_manage_scope(&identity.scope.tenant, &identity.scope.namespace) {
        return Err(super::tenant_forbidden(
            &identity.scope.namespace,
            &identity.scope.tenant,
        ));
    }
    // A cursor is continuation, never authorization. Recheck current grants on
    // every request and bind continuation to the authenticated query context.
    let binding = format!(
        "{:x}",
        Sha256::digest(
            serde_json::json!([
                "retention-list-v1",
                identity.scope,
                identity.id,
                identity.principal,
                identity.auth_method,
                identity.role,
                identity.grants
            ])
            .to_string()
        )
    );
    let mut cursor = match params.cursor.as_deref() {
        Some(raw) => {
            if raw.len() > CURSOR_LIMIT {
                return Err(invalid("retention cursor is too long"));
            }
            let cursor: Cursor =
                serde_json::from_str(raw).map_err(|_| invalid("invalid retention cursor"))?;
            if cursor.version != 1
                || cursor.binding != binding
                || cursor.limit != params.limit
                || cursor.offset != params.offset
                || cursor.remaining_offset > cursor.offset
            {
                return Err(invalid("retention cursor belongs to another query"));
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
    let page = catalog_index::page(
        store,
        &identity.scope,
        KeyKind::Retention,
        params.cursor.as_ref().map(|_| cursor.after.as_str()),
        params.limit,
    )
    .await
    .map_err(|error| match &error {
        StateError::Backend(message) if message.contains("cursor") => invalid(message),
        _ => error_response(StatusCode::SERVICE_UNAVAILABLE, &error.to_string()),
    })?;
    let mut policies = Vec::new();
    for (_, raw) in page.entries {
        let policy: RetentionPolicy = serde_json::from_str(&raw)
            .map_err(|error| error_response(StatusCode::SERVICE_UNAVAILABLE, &error.to_string()))?;
        if cursor.remaining_offset > 0 {
            cursor.remaining_offset -= 1;
        } else {
            policies.push(policy_to_response(&policy));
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
            "retention continuation exceeds cursor budget",
        ));
    }
    Ok(ListRetentionResponse {
        count: policies.len(),
        policies,
        next_cursor,
        examined: page.examined,
        index_migration: page.index_migration,
    })
}
