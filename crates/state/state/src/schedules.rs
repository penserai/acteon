//! Durable mutation ownership for silences and time intervals. Each mutation
//! commits its record and publication revision together. All writers must use
//! this service before relying on the revision fence.

use acteon_core::{Silence, TimeInterval};
use chrono::{DateTime, Utc};
use serde::{Serialize, de::DeserializeOwned};

use crate::{
    BatchChange, BatchCondition, ConditionalMutation, KeyKind, PublicationRevision, StateError,
    StateKey, StateStore, SyncDomain, sync_version_key,
};

const ATTEMPTS: usize = 8;

#[derive(Debug, thiserror::Error)]
pub enum ScheduleError {
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Store(#[from] StateError),
}

impl From<serde_json::Error> for ScheduleError {
    fn from(error: serde_json::Error) -> Self {
        Self::Invalid(error.to_string())
    }
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for acteon_core::Silence {}
    impl Sealed for acteon_core::TimeInterval {}
}

/// The schedule records covered by atomic publication revisions.
pub trait ScheduleRecord:
    sealed::Sealed + Serialize + DeserializeOwned + Clone + Send + Sync
{
    const DOMAIN: SyncDomain;
    fn key(&self) -> StateKey;
    fn same_identity(&self, other: &Self) -> bool;
    fn validate(&self) -> Result<(), String>;
    fn validate_new_identity(&self) -> Result<(), String>;
}

#[must_use]
pub fn silence_key(id: &str) -> StateKey {
    StateKey::new("_system", "_silences", KeyKind::Silence, id)
}

#[must_use]
pub fn interval_key(namespace: &str, tenant: &str, name: &str) -> StateKey {
    StateKey::new(
        "_system",
        "_time_intervals",
        KeyKind::TimeInterval,
        format!("{namespace}:{tenant}:{name}"),
    )
}

impl ScheduleRecord for Silence {
    const DOMAIN: SyncDomain = SyncDomain::Silences;
    fn key(&self) -> StateKey {
        silence_key(&self.id)
    }
    fn same_identity(&self, other: &Self) -> bool {
        self.id == other.id && self.namespace == other.namespace && self.tenant == other.tenant
    }
    fn validate(&self) -> Result<(), String> {
        Silence::validate(self)
    }
    fn validate_new_identity(&self) -> Result<(), String> {
        if self.id.is_empty() || self.namespace.is_empty() || self.tenant.is_empty() {
            return Err("silence identity and scope must not be empty".into());
        }
        Ok(())
    }
}

impl ScheduleRecord for TimeInterval {
    const DOMAIN: SyncDomain = SyncDomain::TimeIntervals;
    fn key(&self) -> StateKey {
        interval_key(&self.namespace, &self.tenant, &self.name)
    }
    fn same_identity(&self, other: &Self) -> bool {
        self.name == other.name && self.namespace == other.namespace && self.tenant == other.tenant
    }
    fn validate(&self) -> Result<(), String> {
        TimeInterval::validate(self)
    }
    fn validate_new_identity(&self) -> Result<(), String> {
        // Preserve legacy keys, but prevent new composite-key aliases. Existing
        // records can still be read, updated and deleted through their exact scope.
        for value in [&self.namespace, &self.tenant, &self.name] {
            if value.chars().any(|c| c == ':' || c.is_control()) {
                return Err(
                    "time interval identity contains a reserved delimiter/control character".into(),
                );
            }
        }
        Ok(())
    }
}

pub struct Observed<T> {
    value: T,
    key: StateKey,
    raw: String,
    version: u64,
}

impl<T> Observed<T> {
    #[must_use]
    pub fn value(&self) -> &T {
        &self.value
    }
}

async fn load_key<T: ScheduleRecord>(
    store: &dyn StateStore,
    key: StateKey,
) -> Result<Option<Observed<T>>, ScheduleError> {
    let Some((raw, version)) = store.get_versioned(&key).await? else {
        return Ok(None);
    };
    let value: T = serde_json::from_str(&raw)?;
    if value.key() != key {
        return Err(ScheduleError::Invalid(
            "schedule canonical identity mismatch".into(),
        ));
    }
    Ok(Some(Observed {
        value,
        key,
        raw,
        version,
    }))
}

pub async fn load_silence(
    store: &dyn StateStore,
    id: &str,
) -> Result<Option<Observed<Silence>>, ScheduleError> {
    load_key(store, silence_key(id)).await
}

pub async fn load_interval(
    store: &dyn StateStore,
    namespace: &str,
    tenant: &str,
    name: &str,
) -> Result<Option<Observed<TimeInterval>>, ScheduleError> {
    let observed = load_key::<TimeInterval>(store, interval_key(namespace, tenant, name)).await?;
    if let Some(observed) = &observed {
        let value = observed.value();
        if value.namespace != namespace || value.tenant != tenant || value.name != name {
            return Err(ScheduleError::Invalid(
                "time interval key aliases a different identity".into(),
            ));
        }
    }
    Ok(observed)
}

pub async fn create<T: ScheduleRecord>(
    store: &dyn StateStore,
    record: &T,
) -> Result<(), ScheduleError> {
    record.validate().map_err(ScheduleError::Invalid)?;
    record
        .validate_new_identity()
        .map_err(ScheduleError::Invalid)?;
    let key = record.key();
    let raw = serde_json::to_string(record)?;
    for _ in 0..ATTEMPTS {
        let revision = PublicationRevision::read(store, sync_version_key(T::DOMAIN)).await?;
        if store.get_versioned(&key).await?.is_some() {
            return Err(ScheduleError::Conflict("schedule already exists".into()));
        }
        if crate::catalog_index::commit(
            store,
            &[
                ConditionalMutation {
                    key: &key,
                    condition: BatchCondition::Absent,
                    change: BatchChange::Put(&raw),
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
pub async fn replace_observed<T: ScheduleRecord>(
    store: &dyn StateStore,
    observed: &Observed<T>,
    record: &T,
) -> Result<bool, ScheduleError> {
    record.validate().map_err(ScheduleError::Invalid)?;
    commit_replacement(store, observed, record).await
}

async fn commit_replacement<T: ScheduleRecord>(
    store: &dyn StateStore,
    observed: &Observed<T>,
    record: &T,
) -> Result<bool, ScheduleError> {
    if !record.same_identity(observed.value()) {
        return Err(ScheduleError::Conflict(
            "schedule identity and scope are immutable".into(),
        ));
    }
    let revision = PublicationRevision::read(store, sync_version_key(T::DOMAIN)).await?;
    let raw = serde_json::to_string(record)?;
    Ok(crate::catalog_index::commit(
        store,
        &[
            ConditionalMutation {
                key: &observed.key,
                condition: BatchCondition::Matches {
                    version: observed.version,
                    value: &observed.raw,
                },
                change: BatchChange::Put(&raw),
            },
            revision.mutation(),
        ],
    )
    .await?)
}

/// Soft expiration preserves the original start and all identity/audit fields.
/// A future-start silence intentionally becomes an empty time window; ordinary
/// creation and editing still require an end strictly after the start.
pub async fn expire_silence(
    store: &dyn StateStore,
    observed: &Observed<Silence>,
    now: DateTime<Utc>,
) -> Result<bool, ScheduleError> {
    let mut expired = observed.value().clone();
    expired.ends_at = now;
    expired.updated_at = now;
    commit_replacement(store, observed, &expired).await
}

pub async fn delete_observed<T: ScheduleRecord>(
    store: &dyn StateStore,
    observed: &Observed<T>,
) -> Result<bool, ScheduleError> {
    let revision = PublicationRevision::read(store, sync_version_key(T::DOMAIN)).await?;
    Ok(crate::catalog_index::commit(
        store,
        &[
            ConditionalMutation {
                key: &observed.key,
                condition: BatchCondition::Matches {
                    version: observed.version,
                    value: &observed.raw,
                },
                change: BatchChange::Delete,
            },
            revision.mutation(),
        ],
    )
    .await?)
}

/// Explicit replacement for trusted embedded applications. HTTP patch handlers
/// must use `replace_observed` and reauthorize on every retry instead.
pub async fn upsert<T: ScheduleRecord>(
    store: &dyn StateStore,
    record: &T,
) -> Result<(), ScheduleError> {
    for _ in 0..ATTEMPTS {
        match load_key::<T>(store, record.key()).await? {
            Some(observed) => {
                if replace_observed(store, &observed, record).await? {
                    return Ok(());
                }
            }
            None => match create(store, record).await {
                Ok(()) => return Ok(()),
                Err(ScheduleError::Conflict(_)) => {}
                Err(error) => return Err(error),
            },
        }
    }
    Err(changing())
}

fn changing() -> ScheduleError {
    ScheduleError::Conflict("schedule changed repeatedly; retry the request".into())
}
