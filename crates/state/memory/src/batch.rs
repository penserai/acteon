use std::collections::BTreeMap;

use acteon_state::{BatchChange, BatchCondition, ConditionalMutation, StateError};

use super::{Entry, MemoryStateStore};

impl MemoryStateStore {
    pub(super) fn commit_batch(
        &self,
        batch: &[ConditionalMutation<'_>],
    ) -> Result<bool, StateError> {
        acteon_state::batch::validate_batch(batch)?;
        let _transaction = self
            .transaction
            .write()
            .map_err(|e| StateError::Backend(e.to_string()))?;
        let now = self.clock.monotonic();
        for mutation in batch {
            let row = self.data.get(&mutation.key.canonical());
            let live = row.as_ref().filter(|row| !row.is_expired(now));
            let matches = match mutation.condition {
                BatchCondition::Absent => live.is_none(),
                BatchCondition::Matches { version, value } => {
                    live.is_some_and(|row| row.version == version && row.value == value)
                }
            };
            if !matches {
                return Ok(false);
            }
        }
        // Acquire every potentially poisoned index lock before making any change.
        let indexes: BTreeMap<_, _> = batch
            .iter()
            .filter(|mutation| !matches!(mutation.change, BatchChange::Keep))
            .map(|mutation| {
                (
                    mutation.key.kind.as_str().to_owned(),
                    self.ordered_index(&mutation.key.kind),
                )
            })
            .collect();
        let mut guards = indexes
            .iter()
            .map(|(kind, index)| {
                index
                    .write()
                    .map(|guard| (kind.clone(), guard))
                    .map_err(|e| StateError::Backend(e.to_string()))
            })
            .collect::<Result<BTreeMap<_, _>, _>>()?;
        for mutation in batch {
            let canonical = mutation.key.canonical();
            match mutation.change {
                BatchChange::Keep => {}
                BatchChange::Put(value) => {
                    let version = match mutation.condition {
                        BatchCondition::Absent => 1,
                        BatchCondition::Matches { version, .. } => version + 1,
                    };
                    self.data.insert(
                        canonical.clone(),
                        Entry {
                            value: value.into(),
                            version,
                            expires_at: None,
                        },
                    );
                    guards
                        .get_mut(mutation.key.kind.as_str())
                        .expect("index locked")
                        .insert(canonical);
                }
                BatchChange::Delete => {
                    self.data.remove(&canonical);
                    guards
                        .get_mut(mutation.key.kind.as_str())
                        .expect("index locked")
                        .remove(&canonical);
                }
            }
        }
        Ok(true)
    }
}
