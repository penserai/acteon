//! Scoped discovery for configuration records stored under legacy system keys.
//!
//! Canonical records remain authoritative. Writers commit their discovery hints
//! in the same conditional batch. Legacy discovery advances one bounded page at
//! a time, with a durable checkpoint; no partial index is reported as complete.
//! Upgrade every writer before enabling consumers of this index. Retention
//! policies are deliberately unsupported until their writers use atomic batches.
use crate::{KeyKind, StateKey};
use acteon_core::TenantContext;
use serde::Deserialize;

mod mutation;
mod query;
pub use mutation::commit;
pub(crate) use mutation::prepare;
pub use query::{CatalogPage, page};

fn system_tenant(kind: &KeyKind) -> Option<&'static str> {
    match kind {
        KeyKind::Quota => Some("_quotas"),
        KeyKind::Template | KeyKind::TemplateProfile => Some("_templates"),
        KeyKind::Silence => Some("_silences"),
        KeyKind::TimeInterval => Some("_time_intervals"),
        _ => None,
    }
}

fn source_key(kind: &KeyKind, canonical: &str) -> Option<StateKey> {
    let prefix = format!("_system:{}:{kind}:", system_tenant(kind)?);
    Some(StateKey::new(
        "_system",
        system_tenant(kind)?,
        kind.clone(),
        canonical.strip_prefix(&prefix)?,
    ))
}

fn hint_kind(kind: &KeyKind) -> KeyKind {
    KeyKind::Custom(format!("catalog_discovery_v1_{kind}"))
}
fn hint_key(scope: &TenantContext, source: &StateKey) -> StateKey {
    StateKey::new(
        scope.namespace.as_str(),
        scope.tenant.as_str(),
        hint_kind(&source.kind),
        &source.id,
    )
}

#[derive(Deserialize)]
struct Ownership {
    namespace: String,
    tenant: String,
    id: Option<String>,
    name: Option<String>,
}

/// Index scalar name/ID pointers and blocked quota buckets are not records.
/// Canonical identity and ownership must match before a row becomes discoverable.
fn record_scope(key: &StateKey, raw: &str) -> Option<TenantContext> {
    if key.namespace.as_str() != "_system" || Some(key.tenant.as_str()) != system_tenant(&key.kind)
    {
        return None;
    }
    let record: Ownership = serde_json::from_str(raw).ok()?;
    let id = if key.kind == KeyKind::TimeInterval {
        format!("{}:{}:{}", record.namespace, record.tenant, record.name?)
    } else {
        record.id?
    };
    (id == key.id).then(|| TenantContext::new(record.namespace, record.tenant))
}
