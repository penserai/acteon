use super::{hint_key, record_scope};
use crate::{BatchChange, BatchCondition, ConditionalMutation, StateError, StateKey, StateStore};
use std::collections::BTreeMap;

struct HintChange {
    key: StateKey,
    observed: Option<(String, u64)>,
    replacement: Option<String>,
}
impl HintChange {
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
pub(super) fn condition(observed: Option<&(String, u64)>) -> BatchCondition<'_> {
    observed.map_or(BatchCondition::Absent, |(raw, version)| {
        BatchCondition::Matches {
            version: *version,
            value: raw,
        }
    })
}

/// Prepared index predicates. Preparation performs reads only; cancellation,
/// conflict or an over-budget publication cannot leave partial hints behind.
pub(crate) struct PreparedIndexes<'a> {
    store: &'a dyn StateStore,
    canonical: Vec<ConditionalMutation<'a>>,
    changes: Vec<HintChange>,
}
impl PreparedIndexes<'_> {
    #[must_use]
    pub fn additional_keys(&self) -> usize {
        self.changes.len()
    }

    /// Commit canonical changes and hints together. The portable transaction
    /// limit includes hints; callers can use `additional_keys` to explain a
    /// manifest that must be split before attempting any mutation.
    pub async fn commit(&self) -> Result<bool, StateError> {
        let mut batch = self.canonical.clone();
        batch.extend(self.changes.iter().map(HintChange::mutation));
        crate::batch::validate_batch(&batch)?;
        self.store.conditional_batch(&batch).await
    }
}

/// Prepare scoped hints only for canonical configuration mutations. Unchanged
/// ownership still repairs a missing hint. Deletes never rely on a cache or on
/// a separate lookup of the old record: its exact CAS predicate supplies it.
pub(crate) async fn prepare<'a>(
    store: &'a dyn StateStore,
    canonical: &[ConditionalMutation<'a>],
) -> Result<PreparedIndexes<'a>, StateError> {
    crate::batch::validate_batch(canonical)?;
    let mut planned: BTreeMap<String, (StateKey, Option<String>)> = BTreeMap::new();
    for mutation in canonical {
        if matches!(mutation.change, BatchChange::Keep) {
            continue;
        }
        let old = match mutation.condition {
            BatchCondition::Absent => None,
            BatchCondition::Matches { value, .. } => record_scope(mutation.key, value),
        };
        let new = match mutation.change {
            BatchChange::Put(raw) => record_scope(mutation.key, raw),
            _ => None,
        };
        if let Some(old) = old.as_ref().filter(|old| Some(*old) != new.as_ref()) {
            let key = hint_key(old, mutation.key);
            planned.insert(key.canonical(), (key, None));
        }
        if let Some(new) = new {
            let key = hint_key(&new, mutation.key);
            let value = serde_json::to_string(mutation.key)
                .map_err(|e| StateError::Serialization(e.to_string()))?;
            planned.insert(key.canonical(), (key, Some(value)));
        }
    }
    let mut changes = Vec::new();
    for (_, (key, replacement)) in planned {
        let observed = store.get_versioned(&key).await?;
        // Keep the predicate even if bytes are unchanged. A concurrent delete
        // or legacy-index repair cannot remove a newly published row's hint.
        changes.push(HintChange {
            key,
            observed,
            replacement,
        });
    }
    Ok(PreparedIndexes {
        store,
        canonical: canonical.to_vec(),
        changes,
    })
}

/// Use instead of a raw conditional commit for configuration mutations.
pub async fn commit(
    store: &dyn StateStore,
    canonical: &[ConditionalMutation<'_>],
) -> Result<bool, StateError> {
    prepare(store, canonical).await?.commit().await
}
