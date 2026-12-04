//! Durable template/profile mutation ownership. Names, canonical records and
//! the shared publication revision change together; references never rely on
//! one replica's cache. Upgrade all writers before relying on these fences.

use acteon_core::{
    Template, TemplateProfile, TemplateProfileField, validate_template_content,
    validate_template_name,
};
use serde::{Serialize, de::DeserializeOwned};

use crate::{
    BatchChange, BatchCondition, ConditionalMutation, KeyKind, PublicationRevision, StateError,
    StateKey, StateStore, SyncDomain, sync_version_key,
};

const ATTEMPTS: usize = 8;
const STORE_NS: &str = "_system";
const STORE_TENANT: &str = "_templates";

mod publication;
pub use publication::{StaticCatalogReport, publish_static_manifest};

#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Store(#[from] StateError),
}

impl From<serde_json::Error> for CatalogError {
    fn from(error: serde_json::Error) -> Self {
        Self::Invalid(error.to_string())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Identity<'a> {
    pub id: &'a str,
    pub namespace: &'a str,
    pub tenant: &'a str,
    pub name: &'a str,
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for acteon_core::Template {}
    impl Sealed for acteon_core::TemplateProfile {}
}

/// The two record types sharing the template publication revision.
pub trait CatalogRecord:
    sealed::Sealed + Serialize + DeserializeOwned + Clone + Send + Sync
{
    const KIND: KeyKind;
    fn identity(&self) -> Identity<'_>;
    fn validate_content(&self) -> Result<(), String>;
    fn references(&self) -> Vec<&str>;
}

impl CatalogRecord for Template {
    const KIND: KeyKind = KeyKind::Template;
    fn identity(&self) -> Identity<'_> {
        Identity {
            id: &self.id,
            namespace: &self.namespace,
            tenant: &self.tenant,
            name: &self.name,
        }
    }
    fn validate_content(&self) -> Result<(), String> {
        validate_template_content(&self.content)
    }
    fn references(&self) -> Vec<&str> {
        vec![]
    }
}

impl CatalogRecord for TemplateProfile {
    const KIND: KeyKind = KeyKind::TemplateProfile;
    fn identity(&self) -> Identity<'_> {
        Identity {
            id: &self.id,
            namespace: &self.namespace,
            tenant: &self.tenant,
            name: &self.name,
        }
    }
    fn validate_content(&self) -> Result<(), String> {
        for field in self.fields.values() {
            match field {
                TemplateProfileField::Inline(content) => validate_template_content(content)?,
                TemplateProfileField::Ref { template_ref } => validate_template_name(template_ref)?,
            }
        }
        Ok(())
    }
    fn references(&self) -> Vec<&str> {
        self.fields
            .values()
            .filter_map(|field| match field {
                TemplateProfileField::Ref { template_ref } => Some(template_ref.as_str()),
                TemplateProfileField::Inline(_) => None,
            })
            .collect()
    }
}

pub struct Observed<T> {
    value: T,
    raw: String,
    version: u64,
}

impl<T> Observed<T> {
    #[must_use]
    pub fn value(&self) -> &T {
        &self.value
    }
}

#[must_use]
pub fn record_key<T: CatalogRecord>(id: &str) -> StateKey {
    StateKey::new(STORE_NS, STORE_TENANT, T::KIND, id)
}

#[must_use]
pub fn name_key<T: CatalogRecord>(namespace: &str, tenant: &str, name: &str) -> StateKey {
    StateKey::new(
        STORE_NS,
        STORE_TENANT,
        T::KIND,
        format!("idx:{namespace}:{tenant}:{name}"),
    )
}

fn validate<T: CatalogRecord>(record: &T) -> Result<(), CatalogError> {
    let identity = record.identity();
    validate_template_name(identity.name).map_err(CatalogError::Invalid)?;
    for (label, value) in [
        ("id", identity.id),
        ("namespace", identity.namespace),
        ("tenant", identity.tenant),
    ] {
        if value.is_empty() || value.chars().any(|c| c == ':' || c.is_control()) {
            return Err(CatalogError::Invalid(format!(
                "invalid template {label}: empty or contains a reserved key delimiter/control character"
            )));
        }
    }
    record.validate_content().map_err(CatalogError::Invalid)
}

pub async fn load<T: CatalogRecord>(
    store: &dyn StateStore,
    id: &str,
) -> Result<Option<Observed<T>>, CatalogError> {
    let Some((raw, version)) = store.get_versioned(&record_key::<T>(id)).await? else {
        return Ok(None);
    };
    let value: T = serde_json::from_str(&raw)?;
    validate(&value)?;
    if value.identity().id != id {
        return Err(CatalogError::Invalid(
            "template canonical identity mismatch".into(),
        ));
    }
    Ok(Some(Observed {
        value,
        raw,
        version,
    }))
}

async fn scope_records<T: CatalogRecord>(
    store: &dyn StateStore,
    namespace: &str,
    tenant: &str,
) -> Result<Vec<T>, CatalogError> {
    let rows = store
        .scan_keys(STORE_NS, STORE_TENANT, T::KIND, None)
        .await?;
    let prefix = format!("{STORE_NS}:{STORE_TENANT}:{}:", T::KIND);
    let mut records = vec![];
    for (key, raw) in rows {
        let id = key
            .strip_prefix(&prefix)
            .ok_or_else(|| CatalogError::Invalid("template scan returned a foreign key".into()))?;
        if id.starts_with("idx:") {
            continue;
        }
        let value: T = serde_json::from_str(&raw)?;
        let identity = value.identity();
        if identity.id != id {
            return Err(CatalogError::Invalid(
                "template canonical identity mismatch".into(),
            ));
        }
        if identity.namespace == namespace && identity.tenant == tenant {
            validate(&value)?;
            records.push(value);
        }
    }
    Ok(records)
}

fn condition(observed: Option<&(String, u64)>) -> BatchCondition<'_> {
    observed.map_or(BatchCondition::Absent, |(raw, version)| {
        BatchCondition::Matches {
            version: *version,
            value: raw,
        }
    })
}

async fn check_references<T: CatalogRecord>(
    store: &dyn StateStore,
    record: &T,
) -> Result<(), CatalogError> {
    let references = record.references();
    if references.is_empty() {
        return Ok(());
    }
    let identity = record.identity();
    let templates = scope_records::<Template>(store, identity.namespace, identity.tenant).await?;
    for name in references {
        let count = templates
            .iter()
            .filter(|template| template.name == name)
            .count();
        if count != 1 {
            return Err(CatalogError::Invalid(format!(
                "profile references unknown or ambiguous template '{name}'"
            )));
        }
    }
    Ok(())
}

async fn check_name<T: CatalogRecord>(
    store: &dyn StateStore,
    record: &T,
) -> Result<(), CatalogError> {
    let identity = record.identity();
    // Legacy orphans still own their name even when their index is missing.
    for existing in scope_records::<T>(store, identity.namespace, identity.tenant).await? {
        let other = existing.identity();
        if other.name == identity.name && other.id != identity.id {
            return Err(CatalogError::Conflict(format!(
                "a {} named '{}' already exists in this scope",
                T::KIND,
                identity.name
            )));
        }
    }
    Ok(())
}

async fn index_observation<T: CatalogRecord>(
    store: &dyn StateStore,
    record: &T,
) -> Result<(StateKey, Option<(String, u64)>), CatalogError> {
    let identity = record.identity();
    let key = name_key::<T>(identity.namespace, identity.tenant, identity.name);
    let observed = store.get_versioned(&key).await?;
    if let Some((id, _)) = &observed
        && id != identity.id
        && load::<T>(store, id).await?.is_some()
    {
        return Err(CatalogError::Conflict(
            "template name index is owned by a different record".into(),
        ));
    }
    Ok((key, observed))
}

pub async fn create<T: CatalogRecord>(
    store: &dyn StateStore,
    record: &T,
) -> Result<(), CatalogError> {
    validate(record)?;
    let identity = record.identity();
    let key = record_key::<T>(identity.id);
    let raw = serde_json::to_string(record)?;
    for _ in 0..ATTEMPTS {
        let revision =
            PublicationRevision::read(store, sync_version_key(SyncDomain::Templates)).await?;
        if store.get_versioned(&key).await?.is_some() {
            return Err(CatalogError::Conflict(
                "template/profile ID already exists".into(),
            ));
        }
        let (index_key, index) = index_observation(store, record).await?;
        check_name(store, record).await?;
        check_references(store, record).await?;
        if crate::catalog_index::commit(
            store,
            &[
                ConditionalMutation {
                    key: &key,
                    condition: BatchCondition::Absent,
                    change: BatchChange::Put(&raw),
                },
                ConditionalMutation {
                    key: &index_key,
                    condition: condition(index.as_ref()),
                    change: BatchChange::Put(identity.id),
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

/// False requires the caller to reload, reauthorize and reapply its patch.
pub async fn replace_observed<T: CatalogRecord>(
    store: &dyn StateStore,
    observed: &Observed<T>,
    replacement: &T,
) -> Result<bool, CatalogError> {
    validate(replacement)?;
    if observed.value.identity() != replacement.identity() {
        return Err(CatalogError::Conflict(
            "template identity, scope and name are immutable".into(),
        ));
    }
    let revision =
        PublicationRevision::read(store, sync_version_key(SyncDomain::Templates)).await?;
    let (index_key, index) = index_observation(store, replacement).await?;
    check_name(store, replacement).await?;
    check_references(store, replacement).await?;
    let identity = replacement.identity();
    let key = record_key::<T>(identity.id);
    let raw = serde_json::to_string(replacement)?;
    Ok(crate::catalog_index::commit(
        store,
        &[
            ConditionalMutation {
                key: &key,
                condition: BatchCondition::Matches {
                    version: observed.version,
                    value: &observed.raw,
                },
                change: BatchChange::Put(&raw),
            },
            ConditionalMutation {
                key: &index_key,
                condition: condition(index.as_ref()),
                change: BatchChange::Put(identity.id),
            },
            revision.mutation(),
        ],
    )
    .await?)
}

/// Delete only the exact authorized incarnation; template deletion checks all
/// persisted profiles in its scope under the same revision fence.
pub async fn delete_observed<T: CatalogRecord>(
    store: &dyn StateStore,
    observed: &Observed<T>,
) -> Result<bool, CatalogError> {
    let revision =
        PublicationRevision::read(store, sync_version_key(SyncDomain::Templates)).await?;
    let identity = observed.value.identity();
    let index_key = name_key::<T>(identity.namespace, identity.tenant, identity.name);
    let index = store.get_versioned(&index_key).await?;
    // Older duplicate creates may have left an orphan canonical record. Its
    // deletion cannot remove the name index belonging to the surviving record.
    let index_change = if index.as_ref().is_some_and(|(id, _)| id != identity.id) {
        BatchChange::Keep
    } else {
        BatchChange::Delete
    };
    if T::KIND == KeyKind::Template {
        let profiles =
            scope_records::<TemplateProfile>(store, identity.namespace, identity.tenant).await?;
        if let Some(profile) = profiles
            .iter()
            .find(|profile| profile.references().contains(&identity.name))
        {
            return Err(CatalogError::Conflict(format!(
                "template '{}' is referenced by profile '{}'",
                identity.name, profile.name
            )));
        }
    }
    let key = record_key::<T>(identity.id);
    Ok(crate::catalog_index::commit(
        store,
        &[
            ConditionalMutation {
                key: &key,
                condition: BatchCondition::Matches {
                    version: observed.version,
                    value: &observed.raw,
                },
                change: BatchChange::Delete,
            },
            ConditionalMutation {
                key: &index_key,
                condition: condition(index.as_ref()),
                change: index_change,
            },
            revision.mutation(),
        ],
    )
    .await?)
}

fn changing() -> CatalogError {
    CatalogError::Conflict("template catalog is changing too quickly; retry the request".into())
}
