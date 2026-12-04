//! Scope reads and accepted local changes share a publication generation.
//! Durable writers invalidate a bucket instead of warming an incomplete one.

use std::collections::HashMap;

use acteon_core::QuotaPolicy;
use acteon_state::{StateStore, quotas::QuotaMutationError};
use chrono::{DateTime, Utc};
use parking_lot::RwLock;

const CACHE_TTL_SECS: i64 = 60;
const LOAD_ATTEMPTS: usize = 8;

#[derive(Debug, Clone)]
pub(crate) struct CachedPolicy {
    pub(crate) policies: Vec<QuotaPolicy>,
    pub(crate) cached_at: DateTime<Utc>,
}

#[cfg(test)]
mod tests;

struct Snapshot {
    buckets: HashMap<String, CachedPolicy>,
    generation: u64,
}

pub(crate) struct QuotaCache {
    snapshot: RwLock<Snapshot>,
}

impl QuotaCache {
    pub(crate) fn new(buckets: HashMap<String, CachedPolicy>) -> Self {
        Self {
            snapshot: RwLock::new(Snapshot {
                buckets,
                generation: 0,
            }),
        }
    }

    pub(crate) fn all(&self) -> Vec<QuotaPolicy> {
        self.snapshot
            .read()
            .buckets
            .values()
            .flat_map(|bucket| bucket.policies.clone())
            .collect()
    }

    /// In-process configuration API, also used by embedders without persistence.
    pub(crate) fn set(&self, policy: QuotaPolicy, now: DateTime<Utc>) {
        let mut snapshot = self.snapshot.write();
        snapshot.generation += 1;
        let key = format!("{}:{}", policy.namespace, policy.tenant);
        let bucket = snapshot.buckets.entry(key).or_insert_with(|| CachedPolicy {
            policies: vec![],
            cached_at: now,
        });
        bucket.cached_at = now;
        if let Some(slot) = bucket.policies.iter_mut().find(|p| p.id == policy.id) {
            *slot = policy;
        } else {
            bucket.policies.push(policy);
        }
    }

    pub(crate) fn remove(&self, namespace: &str, tenant: &str, id: &str) -> Option<QuotaPolicy> {
        let mut snapshot = self.snapshot.write();
        // Even a missing bucket may have a cold read in flight.
        snapshot.generation += 1;
        let key = format!("{namespace}:{tenant}");
        let bucket = snapshot.buckets.get_mut(&key)?;
        let pos = bucket.policies.iter().position(|policy| policy.id == id)?;
        let removed = bucket.policies.remove(pos);
        if bucket.policies.is_empty() {
            snapshot.buckets.remove(&key);
        }
        Some(removed)
    }

    pub(crate) fn invalidate(&self, namespace: &str, tenant: &str) {
        let mut snapshot = self.snapshot.write();
        snapshot.generation += 1;
        snapshot.buckets.remove(&format!("{namespace}:{tenant}"));
    }

    pub(crate) fn invalidate_all(&self) {
        let mut snapshot = self.snapshot.write();
        snapshot.generation += 1;
        snapshot.buckets.clear();
    }

    pub(crate) async fn load(
        &self,
        store: &dyn StateStore,
        namespace: &str,
        tenant: &str,
        now: DateTime<Utc>,
    ) -> Result<Vec<QuotaPolicy>, QuotaMutationError> {
        let key = format!("{namespace}:{tenant}");
        for _ in 0..LOAD_ATTEMPTS {
            let generation = {
                let snapshot = self.snapshot.read();
                if let Some(bucket) = snapshot.buckets.get(&key)
                    && (now - bucket.cached_at).num_seconds() < CACHE_TTL_SECS
                {
                    return Ok(bucket.policies.clone());
                }
                snapshot.generation
            };
            let loaded = acteon_state::quotas::load_scope(store, namespace, tenant).await;
            let mut snapshot = self.snapshot.write();
            if snapshot.generation != generation {
                // Discard errors too: a now-obsolete store read must not bypass
                // a newer accepted local policy through fail-open handling.
                continue;
            }
            let policies = loaded?;
            snapshot.generation += 1;
            snapshot.buckets.insert(
                key.clone(),
                CachedPolicy {
                    policies: policies.clone(),
                    cached_at: now,
                },
            );
            return Ok(policies);
        }
        Err(QuotaMutationError::Conflict(
            "quota cache changed repeatedly during lookup".into(),
        ))
    }
}
