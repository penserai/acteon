//! Bounded migration repair for canonical rows written by older, non-atomic
//! writers. Canonical records are durable work items; retries/restarts are safe.

use crate::scan::{ScanBudget, ScanProgress, ScanStats};

use super::{
    BatchChange, BatchCondition, CAS_ATTEMPTS, ConditionalMutation, IndexSnapshot, KeyKind,
    MAX_POLICIES_PER_BUCKET, QuotaMutationError, QuotaPolicy, StateStore, changing, load,
    policy_key,
};

#[derive(Default)]
pub struct QuotaRepairProgress {
    scan: ScanProgress,
    audit: Option<BlockedAudit>,
}

struct BlockedAudit {
    index: IndexSnapshot,
    scan: ScanProgress,
    rows: Vec<(QuotaPolicy, String, u64)>,
}

impl QuotaRepairProgress {
    /// Advance one bounded maintenance turn. Oversized scopes remain blocked
    /// until operators delete excess policies and a complete fenced audit proves
    /// that all remaining canonical policies fit the enforcement budget.
    pub async fn tick(
        &mut self,
        store: &dyn StateStore,
        budget: ScanBudget,
    ) -> Result<ScanStats, QuotaMutationError> {
        if let Some(audit) = self.audit.take() {
            // A failed/cancelled audit must restart, never skip its failed row
            // and later unblock from an incomplete snapshot.
            let (audit, stats) = audit_turn(store, audit, budget).await?;
            self.audit = audit;
            return Ok(stats);
        }
        let mut tick = self.scan.tick(budget)?;
        let mut audit_scope = None;
        while let Some((canonical, _)) = tick
            .next(|after, limit| async move {
                store
                    .scan_keys_page_bounded(
                        "_system",
                        "_quotas",
                        KeyKind::Quota,
                        None,
                        after.as_deref(),
                        limit,
                    )
                    .await
            })
            .await?
        {
            if let Some(id) = canonical.strip_prefix("_system:_quotas:quota:idx:") {
                if let Some((namespace, tenant)) = id.split_once(':') {
                    let index = IndexSnapshot::load(store, namespace, tenant).await?;
                    if index.blocked {
                        audit_scope = Some(index);
                        break;
                    }
                }
            } else if let Some(id) = canonical.strip_prefix("_system:_quotas:quota:") {
                repair_policy(store, id).await?;
            }
        }
        let stats = tick.stats();
        if let Some(index) = audit_scope {
            self.audit = Some(BlockedAudit {
                index,
                scan: ScanProgress::default(),
                rows: vec![],
            });
        }
        Ok(stats)
    }
}

async fn repair_policy(store: &dyn StateStore, id: &str) -> Result<(), QuotaMutationError> {
    let key = policy_key(id);
    for _ in 0..CAS_ATTEMPTS {
        let Some((raw, version)) = store.get_versioned(&key).await? else {
            return Ok(());
        };
        let policy: QuotaPolicy = serde_json::from_str(&raw)?;
        policy
            .validate_scope()
            .map_err(QuotaMutationError::Invalid)?;
        if policy.id != id {
            return Err(QuotaMutationError::Invalid(
                "quota canonical identity mismatch".into(),
            ));
        }
        let mut index = IndexSnapshot::load(store, &policy.namespace, &policy.tenant).await?;
        if index.blocked {
            return Ok(());
        }
        let mut ids = Vec::with_capacity(index.ids.len() + 1);
        for candidate in &index.ids {
            if ids.contains(candidate) {
                continue;
            }
            let Some(current) = load(store, candidate).await? else {
                continue;
            };
            if current.namespace == policy.namespace && current.tenant == policy.tenant {
                ids.push(candidate.clone());
            }
        }
        if !ids.contains(&policy.id) {
            if ids.len() == MAX_POLICIES_PER_BUCKET {
                // Never disable/drop an authoritative policy to satisfy the
                // index cap. Persist a bounded marker that makes readers fail
                // closed until a complete audit can safely restore discovery.
                index.blocked = true;
            } else {
                // Legacy failed creates can leave duplicate scopes. Both live
                // canonical policies must remain discoverable for administration
                // and enforcement; ordinary creates still reject duplicates.
                ids.push(policy.id.clone());
            }
        }
        let payload = index.payload(ids)?;
        if index
            .observed
            .as_ref()
            .is_some_and(|(raw, _)| raw == &payload)
        {
            return Ok(());
        }
        if store
            .conditional_batch(&[
                ConditionalMutation {
                    key: &key,
                    condition: BatchCondition::Matches {
                        version,
                        value: &raw,
                    },
                    change: BatchChange::Keep,
                },
                ConditionalMutation {
                    key: &index.key,
                    condition: index.condition(),
                    change: BatchChange::Put(&payload),
                },
            ])
            .await?
        {
            return Ok(());
        }
    }
    Err(changing())
}

async fn audit_turn(
    store: &dyn StateStore,
    mut audit: BlockedAudit,
    budget: ScanBudget,
) -> Result<(Option<BlockedAudit>, ScanStats), QuotaMutationError> {
    let mut tick = audit.scan.tick(budget)?;
    let mut over_capacity = false;
    while let Some((canonical, _)) = tick
        .next(|after, limit| async move {
            store
                .scan_keys_page_bounded(
                    "_system",
                    "_quotas",
                    KeyKind::Quota,
                    None,
                    after.as_deref(),
                    limit,
                )
                .await
        })
        .await?
    {
        let Some(id) = canonical.strip_prefix("_system:_quotas:quota:") else {
            continue;
        };
        if id.starts_with("idx:") {
            continue;
        }
        let Some((raw, version)) = store.get_versioned(&policy_key(id)).await? else {
            continue;
        };
        let policy: QuotaPolicy = serde_json::from_str(&raw)?;
        if policy.namespace != audit.index.namespace || policy.tenant != audit.index.tenant {
            continue;
        }
        policy
            .validate_scope()
            .map_err(QuotaMutationError::Invalid)?;
        if policy.id != id {
            return Err(QuotaMutationError::Invalid(
                "quota canonical identity mismatch".into(),
            ));
        }
        if audit.rows.iter().any(|(previous, _, _)| previous.id == id) {
            continue;
        }
        if audit.rows.len() == MAX_POLICIES_PER_BUCKET {
            over_capacity = true;
            break;
        }
        audit.rows.push((policy, raw, version));
    }
    let stats = tick.stats();
    if over_capacity {
        return Ok((None, stats));
    }
    if !stats.traversal_complete {
        return Ok((Some(audit), stats));
    }
    let ids: Vec<_> = audit
        .rows
        .iter()
        .map(|(policy, _, _)| policy.id.clone())
        .collect();
    let payload = serde_json::to_string(&ids)?;
    let keys: Vec<_> = ids.iter().map(|id| policy_key(id)).collect();
    let mut commit: Vec<_> = audit
        .rows
        .iter()
        .zip(&keys)
        .map(|((_, raw, version), key)| ConditionalMutation {
            key,
            condition: BatchCondition::Matches {
                version: *version,
                value: raw,
            },
            change: BatchChange::Keep,
        })
        .collect();
    commit.push(ConditionalMutation {
        key: &audit.index.key,
        condition: audit.index.condition(),
        change: BatchChange::Put(&payload),
    });
    // Every modern mutation advances the index. A conflict leaves the marker
    // intact; a future maintenance pass captures a fresh audit. All replicas
    // must use atomic writers before the legacy migration can be considered done.
    store.conditional_batch(&commit).await?;
    Ok((None, stats))
}
