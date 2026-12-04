//! Scope reads and accepted local changes share a publication generation.
//! Durable writers invalidate a bucket instead of warming an incomplete one.

use std::collections::HashMap;

use acteon_core::QuotaPolicy;
use acteon_state::{StateStore, quotas::QuotaMutationError};
use chrono::{DateTime, Utc};
use parking_lot::RwLock;

const CACHE_TTL_SECS: i64 = 60;
const LOAD_ATTEMPTS: usize = 8;
const MAX_CACHED_BUCKETS: usize = 1024;

#[derive(Debug, Clone)]
struct CachedPolicy {
    policies: Vec<QuotaPolicy>,
    cached_at: DateTime<Utc>,
}

#[cfg(test)]
mod tests;

struct Snapshot {
    // Builder and embedding API definitions are configuration, not expiring
    // observations of the distributed store.
    local: HashMap<String, Vec<QuotaPolicy>>,
    buckets: HashMap<String, CachedPolicy>,
    generation: u64,
}

pub(crate) struct QuotaCache {
    snapshot: RwLock<Snapshot>,
}

impl QuotaCache {
    pub(crate) fn new(local: HashMap<String, Vec<QuotaPolicy>>) -> Self {
        Self {
            snapshot: RwLock::new(Snapshot {
                local,
                buckets: HashMap::new(),
                generation: 0,
            }),
        }
    }

    pub(crate) fn all(&self) -> Vec<QuotaPolicy> {
        let snapshot = self.snapshot.read();
        let mut policies: Vec<_> = snapshot.local.values().flatten().cloned().collect();
        for (key, bucket) in &snapshot.buckets {
            for policy in &bucket.policies {
                if !snapshot
                    .local
                    .get(key)
                    .is_some_and(|local| local.iter().any(|local| local.id == policy.id))
                {
                    policies.push(policy.clone());
                }
            }
        }
        policies
    }

    /// In-process configuration API, also used by embedders without persistence.
    pub(crate) fn set(&self, policy: QuotaPolicy) {
        let mut snapshot = self.snapshot.write();
        snapshot.generation += 1;
        let key = format!("{}:{}", policy.namespace, policy.tenant);
        let bucket = snapshot.local.entry(key).or_default();
        if let Some(slot) = bucket.iter_mut().find(|p| p.id == policy.id) {
            *slot = policy;
        } else {
            bucket.push(policy);
        }
    }

    pub(crate) fn remove(&self, namespace: &str, tenant: &str, id: &str) -> Option<QuotaPolicy> {
        let mut snapshot = self.snapshot.write();
        // Even a missing bucket may have a cold read in flight.
        snapshot.generation += 1;
        let key = format!("{namespace}:{tenant}");
        let cached = snapshot.buckets.remove(&key);
        let removed = snapshot.local.get_mut(&key).and_then(|bucket| {
            let pos = bucket.iter().position(|policy| policy.id == id)?;
            Some(bucket.remove(pos))
        });
        if snapshot.local.get(&key).is_some_and(Vec::is_empty) {
            snapshot.local.remove(&key);
        }
        removed.or_else(|| cached?.policies.into_iter().find(|policy| policy.id == id))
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
                    return merge_policies(
                        &bucket.policies,
                        snapshot.local.get(&key).map(Vec::as_slice),
                    );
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
            let policies = match loaded {
                Ok(policies) => policies,
                Err(QuotaMutationError::Store(error)) if snapshot.local.contains_key(&key) => {
                    tracing::warn!(%error, "distributed quota lookup failed; retaining local policy enforcement");
                    return merge_policies(&[], snapshot.local.get(&key).map(Vec::as_slice));
                }
                Err(error) => return Err(error),
            };
            let combined = merge_policies(&policies, snapshot.local.get(&key).map(Vec::as_slice))?;
            snapshot.generation += 1;
            // Empty observations have the same finite budget as populated
            // buckets. Arbitrary tenant misses cannot grow this cache forever.
            if !snapshot.buckets.contains_key(&key) && snapshot.buckets.len() >= MAX_CACHED_BUCKETS
            {
                snapshot
                    .buckets
                    .retain(|_, bucket| (now - bucket.cached_at).num_seconds() < CACHE_TTL_SECS);
                if snapshot.buckets.len() >= MAX_CACHED_BUCKETS {
                    let oldest = snapshot
                        .buckets
                        .iter()
                        .min_by_key(|(_, bucket)| bucket.cached_at)
                        .map(|(key, _)| key.clone());
                    if let Some(oldest) = oldest {
                        snapshot.buckets.remove(&oldest);
                    }
                }
            }
            snapshot.buckets.insert(
                key.clone(),
                CachedPolicy {
                    policies,
                    cached_at: now,
                },
            );
            return Ok(combined);
        }
        Err(QuotaMutationError::Conflict(
            "quota cache changed repeatedly during lookup".into(),
        ))
    }
}

fn merge_policies(
    durable: &[QuotaPolicy],
    local: Option<&[QuotaPolicy]>,
) -> Result<Vec<QuotaPolicy>, QuotaMutationError> {
    let mut combined = durable.to_vec();
    for policy in local.into_iter().flatten() {
        policy
            .validate_scope()
            .map_err(QuotaMutationError::Invalid)?;
        if let Some(existing) = combined
            .iter_mut()
            .find(|existing| existing.id == policy.id)
        {
            if existing.namespace != policy.namespace
                || existing.tenant != policy.tenant
                || existing.provider != policy.provider
                || existing.principal != policy.principal
            {
                return Err(QuotaMutationError::Invalid(
                    "local and durable quota identity disagree".into(),
                ));
            }
            *existing = policy.clone();
        } else {
            combined.push(policy.clone());
        }
    }
    if combined.len() > acteon_core::MAX_POLICIES_PER_BUCKET {
        return Err(QuotaMutationError::Invalid(
            "combined local and durable quota bucket exceeds policy cap".into(),
        ));
    }
    let mut scopes = std::collections::HashSet::new();
    for policy in &combined {
        if !scopes.insert((&policy.provider, &policy.principal, policy.per_principal)) {
            return Err(QuotaMutationError::Invalid(
                "combined local and durable quota bucket contains duplicate scopes".into(),
            ));
        }
    }
    Ok(combined)
}
