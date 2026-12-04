//! Retain the original dispatch input before enrichment, templates or rerouting.
//! This is diagnostic/replay input, never execution authority. Tokio scopes it
//! to the current future; spawned child work does not inherit the source.
use acteon_core::Action;

tokio::task_local! { static ORIGINAL: Action; }

pub async fn with_original_action<F: std::future::Future>(action: Action, future: F) -> F::Output {
    ORIGINAL.scope(action, future).await
}

pub(crate) fn original_action(selected: &Action) -> Action {
    ORIGINAL
        .try_with(|source| {
            if source.id == selected.id
                && source.namespace == selected.namespace
                && source.tenant == selected.tenant
            {
                source.clone()
            } else {
                selected.clone()
            }
        })
        .unwrap_or_else(|_| selected.clone())
}
