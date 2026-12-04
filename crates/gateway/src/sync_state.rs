//! Revision-fenced configuration caches. A scan is publishable only while both
//! its durable version and its local generation remain unchanged. Templates
//! and profiles share one cache so readers cannot observe half a publication.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use acteon_state::{StateError, StateStore, SyncDomain};
use parking_lot::{MappedRwLockReadGuard, RwLock};

const SYNC_RECONCILE_EVERY_N_TICKS: u64 = 60;

pub(crate) type ScopedTemplates = HashMap<String, acteon_core::Template>;
type ScopedProfiles = HashMap<String, acteon_core::TemplateProfile>;

mod ownership;
mod quotas;
pub(crate) use ownership::ConfigurationValue;
pub(crate) use quotas::QuotaCache;

#[derive(Clone, Default)]
pub(crate) struct TemplateCatalog {
    pub(crate) templates: HashMap<(String, String), ScopedTemplates>,
    pub(crate) profiles: HashMap<(String, String), ScopedProfiles>,
}

pub(crate) struct ConfigurationCaches {
    pub(crate) quotas: QuotaCache,
    pub(crate) templates: Revisioned<TemplateCatalog>,
    pub(crate) silences:
        Revisioned<HashMap<String, Vec<crate::silence_enforcement::CachedSilence>>>,
    pub(crate) time_intervals: Revisioned<HashMap<String, Vec<acteon_core::TimeInterval>>>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SyncTicket {
    generation: u64,
    version: i64,
}

struct Snapshot<T> {
    value: T,
    local: T,
    durable: T,
    generation: u64,
    version: Option<i64>,
}

pub(crate) struct Revisioned<T> {
    domain: SyncDomain,
    snapshot: RwLock<Snapshot<T>>,
    ticks: AtomicU64,
}

impl<T: ConfigurationValue> Revisioned<T> {
    pub(crate) fn new(domain: SyncDomain, value: T) -> Self {
        Self {
            domain,
            snapshot: RwLock::new(Snapshot {
                local: value.clone(),
                durable: T::default(),
                value,
                generation: 0,
                version: None,
            }),
            ticks: AtomicU64::new(0),
        }
    }

    pub(crate) fn read(&self) -> MappedRwLockReadGuard<'_, T> {
        parking_lot::RwLockReadGuard::map(self.snapshot.read(), |snapshot| &snapshot.value)
    }

    /// Local ownership, the composed snapshot and its fence change together.
    /// Callers cannot mutate a distributed observation through this interface.
    pub(crate) fn edit_local<R>(&self, edit: impl FnOnce(&mut T) -> R) -> R {
        let mut snapshot = self.snapshot.write();
        let result = edit(&mut snapshot.local);
        let mut value = snapshot.durable.clone();
        value.overlay(&snapshot.local);
        snapshot.value = value;
        snapshot.generation += 1;
        snapshot.version = None;
        result
    }

    pub(crate) async fn begin_sync(
        &self,
        state: &dyn StateStore,
        force: bool,
    ) -> Result<Option<SyncTicket>, StateError> {
        // Capture before the awaited read: an edit during that read must also
        // invalidate this scan, including edits whose durable bump failed.
        let generation = self.snapshot.read().generation;
        let version = acteon_state::read_sync_version(state, self.domain).await?;
        let tick = self.ticks.fetch_add(1, Ordering::Relaxed);
        let snapshot = self.snapshot.read();
        Ok((force
            || snapshot.version != Some(version)
            || tick.is_multiple_of(SYNC_RECONCILE_EVERY_N_TICKS))
        .then_some(SyncTicket {
            generation,
            version,
        }))
    }

    pub(crate) async fn install(
        &self,
        state: &dyn StateStore,
        ticket: SyncTicket,
        value: T,
    ) -> Result<bool, StateError> {
        let version = acteon_state::read_sync_version(state, self.domain).await;
        let mut snapshot = self.snapshot.write();
        let version = match version {
            Ok(version) => version,
            Err(error) => {
                snapshot.version = None;
                return Err(error);
            }
        };
        if ticket.version != version || ticket.generation != snapshot.generation {
            // Retry next tick, including when this was a forced reconciliation
            // of a lost durable bump. Never record an uninstalled version.
            snapshot.version = None;
            return Ok(false);
        }
        let mut composed = value.clone();
        composed.overlay(&snapshot.local);
        snapshot.durable = value;
        snapshot.value = composed;
        snapshot.version = Some(version);
        snapshot.generation += 1;
        Ok(true)
    }
}

#[cfg(test)]
mod tests;
