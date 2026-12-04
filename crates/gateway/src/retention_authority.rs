//! Embedded retention configuration is separate from durable observations.
//! Persisted policy reads are bounded and authoritative; no response or startup
//! scan can install an obsolete durable policy as a permanent local override.

use std::collections::HashMap;

use acteon_core::RetentionPolicy;
use acteon_state::{
    StateStore,
    retention::{self, RetentionError},
};
use parking_lot::RwLock;

use crate::Gateway;

struct Snapshot {
    policies: HashMap<String, RetentionPolicy>,
    generation: u64,
}
pub(crate) struct LocalRetention {
    snapshot: RwLock<Snapshot>,
}
impl LocalRetention {
    pub(crate) fn new(policies: HashMap<String, RetentionPolicy>) -> Self {
        Self {
            snapshot: RwLock::new(Snapshot {
                policies,
                generation: 0,
            }),
        }
    }

    async fn load(
        &self,
        store: &dyn StateStore,
        namespace: &str,
        tenant: &str,
    ) -> Result<Option<RetentionPolicy>, RetentionError> {
        let key = format!("{namespace}:{tenant}");
        for _ in 0..2 {
            let generation = {
                let snapshot = self.snapshot.read();
                if let Some(policy) = snapshot.policies.get(&key)
                    && policy.namespace == namespace
                    && policy.tenant == tenant
                {
                    return Ok(Some(policy.clone()));
                }
                snapshot.generation
            };
            let loaded = retention::load_scope(store, namespace, tenant).await;
            if self.snapshot.read().generation == generation {
                return loaded;
            }
            // Discard obsolete errors as well as values when an embedder changes
            // local authority while the durable read is in flight.
        }
        Err(RetentionError::Conflict(
            "embedded retention configuration changed repeatedly".into(),
        ))
    }
}

impl Gateway {
    /// Snapshot explicit embedded retention definitions. Persisted policies are
    /// read from the state store for audit decisions, not copied into this map.
    pub fn retention_policies(&self) -> HashMap<String, RetentionPolicy> {
        self.retention.snapshot.read().policies.clone()
    }

    /// Add an explicit embedded override. REST mutations do not call this API.
    pub fn set_retention_policy(&self, policy: RetentionPolicy) {
        let mut snapshot = self.retention.snapshot.write();
        snapshot.generation += 1;
        snapshot
            .policies
            .insert(format!("{}:{}", policy.namespace, policy.tenant), policy);
    }

    /// Remove an embedded definition; the durable policy becomes visible again.
    pub fn remove_retention_policy(
        &self,
        namespace: &str,
        tenant: &str,
    ) -> Option<RetentionPolicy> {
        let mut snapshot = self.retention.snapshot.write();
        snapshot.generation += 1;
        snapshot.policies.remove(&format!("{namespace}:{tenant}"))
    }

    /// Remove only the named embedded definition, preserving another policy.
    pub fn remove_retention_policy_by_id(
        &self,
        namespace: &str,
        tenant: &str,
        id: &str,
    ) -> Option<RetentionPolicy> {
        let mut snapshot = self.retention.snapshot.write();
        snapshot.generation += 1;
        let key = format!("{namespace}:{tenant}");
        if snapshot
            .policies
            .get(&key)
            .is_some_and(|policy| policy.id == id)
        {
            snapshot.policies.remove(&key)
        } else {
            None
        }
    }

    /// Use current durable authority unless the embedder explicitly overrides
    /// it. Unavailable/ambiguous authority retains audit data without expiry.
    pub(crate) async fn effective_audit_ttl(&self, namespace: &str, tenant: &str) -> Option<u64> {
        let policy = match self
            .retention
            .load(self.state.as_ref(), namespace, tenant)
            .await
        {
            Ok(policy) => policy,
            Err(error) => {
                tracing::warn!(%error, namespace, tenant, "retention authority unavailable; audit record will have no expiry");
                return None;
            }
        };
        if let Some(policy) = policy
            && policy.enabled
        {
            if policy.compliance_hold {
                return None;
            }
            if let Some(ttl) = policy.audit_ttl_seconds {
                return Some(ttl);
            }
        }
        self.audit_ttl_seconds
    }
}

#[cfg(test)]
mod tests;
