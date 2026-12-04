use std::collections::{BTreeMap, BTreeSet, HashSet};

use super::{
    ATTEMPTS, CatalogError, CatalogRecord, Observed, STORE_NS, STORE_TENANT, changing, condition,
    load, name_key, record_key, validate,
};
use crate::{
    BatchChange, ConditionalMutation, PublicationRevision, StateKey, StateStore, SyncDomain,
    sync_version_key,
};
use acteon_core::{Template, TemplateProfile};

#[derive(Debug)]
pub struct StaticCatalogReport {
    pub templates_upserted: usize,
    pub templates_deleted: usize,
    pub profiles_upserted: usize,
    pub profiles_deleted: usize,
}

fn is_static<T: CatalogRecord>(record: &T) -> Result<bool, CatalogError> {
    Ok(serde_json::to_value(record)?["labels"]["_source"].as_str() == Some("toml"))
}

type Name = (String, String, String);

fn name<T: CatalogRecord>(record: &T) -> Name {
    let identity = record.identity();
    (
        identity.namespace.into(),
        identity.tenant.into(),
        identity.name.into(),
    )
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
            condition: condition(self.observed.as_ref()),
            change: self
                .replacement
                .as_deref()
                .map_or(BatchChange::Delete, BatchChange::Put),
        }
    }
}

async fn read_all<T: CatalogRecord>(
    store: &dyn StateStore,
) -> Result<BTreeMap<String, Observed<T>>, CatalogError> {
    let entries = store
        .scan_keys(STORE_NS, STORE_TENANT, T::KIND, None)
        .await?;
    let prefix = format!("{STORE_NS}:{STORE_TENANT}:{}:", T::KIND);
    let mut records = BTreeMap::new();
    for (key, _) in entries {
        let id = key
            .strip_prefix(&prefix)
            .ok_or_else(|| CatalogError::Invalid("template scan returned a foreign key".into()))?;
        if id.starts_with("idx:") {
            continue;
        }
        if let Some(record) = load::<T>(store, id).await? {
            records.insert(id.into(), record);
        }
    }
    Ok(records)
}

fn prepare<T: CatalogRecord>(record: &T, old: Option<&Observed<T>>) -> Result<T, CatalogError> {
    validate(record)?;
    if !is_static(record)? {
        return Err(CatalogError::Invalid(
            "static manifest contains a record without static ownership".into(),
        ));
    }
    let mut value = serde_json::to_value(record)?;
    if let Some(old) = old {
        if !is_static(old.value())? || old.value().identity() != record.identity() {
            return Err(CatalogError::Conflict(
                "template/profile ID is owned by another source or identity".into(),
            ));
        }
        let previous = serde_json::to_value(old.value())?;
        value["created_at"] = previous["created_at"].clone();
        let mut comparable = value.clone();
        comparable["updated_at"] = previous["updated_at"].clone();
        if comparable == previous {
            value = comparable;
        }
    }
    Ok(serde_json::from_value(value)?)
}

struct PlannedSet<T> {
    records: BTreeMap<String, T>,
    affected_names: BTreeSet<Name>,
    deleted: usize,
}

fn plan_set<T: CatalogRecord>(
    desired: &[T],
    existing: &BTreeMap<String, Observed<T>>,
    changes: &mut Vec<Change>,
) -> Result<PlannedSet<T>, CatalogError> {
    let mut records = BTreeMap::new();
    let mut affected_names = BTreeSet::new();
    for (id, old) in existing {
        if is_static(old.value())? {
            affected_names.insert(name(old.value()));
        } else {
            records.insert(id.clone(), old.value().clone());
        }
    }
    let mut ids = HashSet::new();
    for record in desired {
        let identity = record.identity();
        if !ids.insert(identity.id) {
            return Err(CatalogError::Invalid(
                "duplicate template/profile ID in static manifest".into(),
            ));
        }
        let old = existing.get(identity.id);
        let replacement = prepare(record, old)?;
        let payload = serde_json::to_value(&replacement)?;
        let needs_write = match old {
            Some(old) => serde_json::to_value(old.value())? != payload,
            None => true,
        };
        if needs_write {
            changes.push(Change {
                key: record_key::<T>(identity.id),
                observed: old.map(|old| (old.raw.clone(), old.version)),
                replacement: Some(serde_json::to_string(&replacement)?),
            });
        }
        affected_names.insert(name(&replacement));
        records.insert(identity.id.into(), replacement);
    }
    let mut deleted = 0;
    for (id, old) in existing {
        if is_static(old.value())? && !records.contains_key(id) {
            changes.push(Change {
                key: record_key::<T>(id),
                observed: Some((old.raw.clone(), old.version)),
                replacement: None,
            });
            deleted += 1;
        }
    }
    let mut names = HashSet::new();
    for record in records.values() {
        if !names.insert(name(record)) {
            return Err(CatalogError::Conflict(format!(
                "duplicate {} name in the resulting catalog",
                T::KIND
            )));
        }
    }
    Ok(PlannedSet {
        records,
        affected_names,
        deleted,
    })
}

async fn plan_indexes<T: CatalogRecord>(
    store: &dyn StateStore,
    plan: &PlannedSet<T>,
    changes: &mut Vec<Change>,
) -> Result<(), CatalogError> {
    let names: BTreeMap<_, _> = plan
        .records
        .values()
        .map(|record| (name(record), record.identity().id.to_owned()))
        .collect();
    for (namespace, tenant, name) in &plan.affected_names {
        let key = name_key::<T>(namespace, tenant, name);
        let observed = store.get_versioned(&key).await?;
        let replacement = names
            .get(&(namespace.clone(), tenant.clone(), name.clone()))
            .cloned();
        if observed.as_ref().map(|(raw, _)| raw) != replacement.as_ref() {
            changes.push(Change {
                key,
                observed,
                replacement,
            });
        }
    }
    Ok(())
}

fn check_graph(
    templates: &PlannedSet<Template>,
    profiles: &PlannedSet<TemplateProfile>,
) -> Result<(), CatalogError> {
    let names: HashSet<_> = templates.records.values().map(name).collect();
    for profile in profiles.records.values() {
        for reference in profile.references() {
            if !names.contains(&(
                profile.namespace.clone(),
                profile.tenant.clone(),
                reference.into(),
            )) {
                return Err(CatalogError::Conflict(format!(
                    "profile '{}' references unknown template '{reference}' in the resulting catalog",
                    profile.name
                )));
            }
        }
    }
    Ok(())
}

/// Publish templates and profiles together after validating the complete final
/// reference graph. API-managed records remain authoritative. Replacements over
/// the portable transaction budget fail without any changes.
pub async fn publish_static_manifest(
    store: &dyn StateStore,
    templates: &[Template],
    profiles: &[TemplateProfile],
) -> Result<StaticCatalogReport, CatalogError> {
    // Reject malformed desired entries before reading or mutating persistence.
    for record in templates {
        prepare(record, None)?;
    }
    for record in profiles {
        prepare(record, None)?;
    }
    for _ in 0..ATTEMPTS {
        let revision =
            PublicationRevision::read(store, sync_version_key(SyncDomain::Templates)).await?;
        let old_templates = read_all::<Template>(store).await?;
        let old_profiles = read_all::<TemplateProfile>(store).await?;
        let mut changes = vec![];
        let templates_plan = plan_set(templates, &old_templates, &mut changes)?;
        let profiles_plan = plan_set(profiles, &old_profiles, &mut changes)?;
        check_graph(&templates_plan, &profiles_plan)?;
        plan_indexes(store, &templates_plan, &mut changes).await?;
        plan_indexes(store, &profiles_plan, &mut changes).await?;
        if changes.len() + 1 > crate::batch::MAX_BATCH_KEYS {
            return Err(CatalogError::Invalid(format!(
                "template replacement needs {} transaction keys; maximum is {}. Split large replacements into successive complete manifests; no changes were applied",
                changes.len() + 1,
                crate::batch::MAX_BATCH_KEYS
            )));
        }
        let mut batch: Vec<_> = changes.iter().map(Change::mutation).collect();
        batch.push(revision.mutation());
        let discovery = crate::catalog_index::prepare(store, &batch).await?;
        let keys = batch.len() + discovery.additional_keys();
        if keys > crate::batch::MAX_BATCH_KEYS {
            return Err(CatalogError::Invalid(format!(
                "replacement needs {keys} transaction keys including scoped discovery; maximum is {}. Split large replacements into successive complete manifests; no changes were applied",
                crate::batch::MAX_BATCH_KEYS
            )));
        }
        if discovery.commit().await? {
            return Ok(StaticCatalogReport {
                templates_upserted: templates.len(),
                templates_deleted: templates_plan.deleted,
                profiles_upserted: profiles.len(),
                profiles_deleted: profiles_plan.deleted,
            });
        }
    }
    Err(changing())
}
