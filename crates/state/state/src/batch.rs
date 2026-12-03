//! Bounded conditional commits for canonical records and their discovery indexes.

use std::collections::HashSet;

use crate::{StateError, StateKey};

/// Maximum canonical keys checked or changed in a single commit.
pub const MAX_BATCH_KEYS: usize = 64;

#[derive(Clone, Copy, Debug)]
pub enum BatchCondition<'a> {
    /// No live value exists; an expired value counts as absent.
    Absent,
    /// Both the version and raw value observed by `get_versioned` still match.
    Matches { version: u64, value: &'a str },
}

#[derive(Clone, Copy, Debug)]
pub enum BatchChange<'a> {
    /// Check a predicate without changing its value, version or expiry.
    Keep,
    /// Replace with a permanent value. Creates version 1 for an absent row,
    /// otherwise increments the matched version. Clears any previous expiry.
    Put(&'a str),
    Delete,
}

#[derive(Clone, Copy, Debug)]
pub struct ConditionalMutation<'a> {
    pub key: &'a StateKey,
    pub condition: BatchCondition<'a>,
    pub change: BatchChange<'a>,
}

/// Validate before any storage effect, including canonical aliases and portable
/// signed version overflow. Backends may additionally reject payload-size limits.
pub fn validate_batch(batch: &[ConditionalMutation<'_>]) -> Result<(), StateError> {
    if batch.is_empty() || batch.len() > MAX_BATCH_KEYS {
        return Err(StateError::Backend(format!(
            "conditional batch requires 1..={MAX_BATCH_KEYS} keys"
        )));
    }
    let mut keys = HashSet::new();
    for mutation in batch {
        if !keys.insert(mutation.key.canonical()) {
            return Err(StateError::Backend(
                "conditional batch requires distinct canonical keys".into(),
            ));
        }
        if let BatchCondition::Matches { version, .. } = mutation.condition
            && (version == 0
                || version > i64::MAX.cast_unsigned()
                || (version == i64::MAX.cast_unsigned()
                    && matches!(mutation.change, BatchChange::Put(_))))
        {
            return Err(StateError::Backend(
                "conditional batch version is out of range".into(),
            ));
        }
    }
    Ok(())
}
