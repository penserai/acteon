//! A durable configuration publication revision that commits with its records.

use crate::{BatchChange, BatchCondition, ConditionalMutation, StateError, StateKey, StateStore};

/// Observe before reading configuration and include the returned mutation in
/// the same atomic batch as the records. Every writer in that domain must use
/// the revision; otherwise a scan cannot detect phantom insertions/deletions.
pub struct PublicationRevision {
    key: StateKey,
    observed: Option<(String, u64)>,
    next: String,
}

impl PublicationRevision {
    pub async fn read(store: &dyn StateStore, key: StateKey) -> Result<Self, StateError> {
        let observed = store.get_versioned(&key).await?;
        let previous = match &observed {
            None => 0,
            Some((raw, _)) => raw
                .parse::<i64>()
                .ok()
                .filter(|value| *value >= 0)
                .ok_or_else(|| {
                    StateError::Serialization("invalid configuration publication revision".into())
                })?,
        };
        let next = previous
            .checked_add(1)
            .ok_or_else(|| {
                StateError::Serialization("configuration publication revision exhausted".into())
            })?
            .to_string();
        Ok(Self {
            key,
            observed,
            next,
        })
    }

    #[must_use]
    pub fn mutation(&self) -> ConditionalMutation<'_> {
        ConditionalMutation {
            key: &self.key,
            condition: self
                .observed
                .as_ref()
                .map_or(BatchCondition::Absent, |(raw, version)| {
                    BatchCondition::Matches {
                        version: *version,
                        value: raw,
                    }
                }),
            change: BatchChange::Put(&self.next),
        }
    }
}
