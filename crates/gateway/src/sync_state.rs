//! Revision-fenced configuration caches. A scan is publishable only while both
//! its durable version and its local generation remain unchanged. Templates
//! and profiles share one cache so readers cannot observe half a publication.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use acteon_state::{StateError, StateStore, SyncDomain};
use parking_lot::{MappedRwLockReadGuard, MappedRwLockWriteGuard, RwLock};

const SYNC_RECONCILE_EVERY_N_TICKS: u64 = 60;

pub(crate) type ScopedTemplates = HashMap<String, acteon_core::Template>;
type ScopedProfiles = HashMap<String, acteon_core::TemplateProfile>;

mod quotas;
pub(crate) use quotas::{CachedPolicy, QuotaCache};

#[derive(Default)]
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
    generation: u64,
    version: Option<i64>,
}

pub(crate) struct Revisioned<T> {
    domain: SyncDomain,
    snapshot: RwLock<Snapshot<T>>,
    ticks: AtomicU64,
}

impl<T> Revisioned<T> {
    pub(crate) fn new(domain: SyncDomain, value: T) -> Self {
        Self {
            domain,
            snapshot: RwLock::new(Snapshot {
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

    /// Invalidating the scan generation and editing the value share one lock.
    pub(crate) fn write(&self) -> MappedRwLockWriteGuard<'_, T> {
        let mut snapshot = self.snapshot.write();
        snapshot.generation += 1;
        snapshot.version = None;
        parking_lot::RwLockWriteGuard::map(snapshot, |snapshot| &mut snapshot.value)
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
        snapshot.value = value;
        snapshot.version = Some(version);
        snapshot.generation += 1;
        Ok(true)
    }
}

#[cfg(test)]
mod tests;
