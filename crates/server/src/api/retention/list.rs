use acteon_core::RetentionPolicy;
use acteon_state::{KeyKind, StateStore};
use axum::response::Response;

use super::{ListRetentionParams, ListRetentionResponse, policy_to_response};
use crate::{
    api::catalog_page::{self, CatalogQuery},
    auth::identity::CallerIdentity,
};

#[allow(clippy::result_large_err)]
pub(super) async fn page(
    store: &dyn StateStore,
    identity: &CallerIdentity,
    params: &ListRetentionParams,
) -> Result<ListRetentionResponse, Response> {
    let page = catalog_page::page::<RetentionPolicy>(
        store,
        identity,
        CatalogQuery {
            kind: KeyKind::Retention,
            limit: params.limit,
            offset: params.offset,
            cursor: params.cursor.as_deref(),
            filters: serde_json::Value::Null,
        },
        |_| true,
    )
    .await?;
    let policies: Vec<_> = page.entries.iter().map(policy_to_response).collect();
    Ok(ListRetentionResponse {
        count: policies.len(),
        policies,
        next_cursor: page.next_cursor,
        examined: page.examined,
        index_migration: page.index_migration,
    })
}
