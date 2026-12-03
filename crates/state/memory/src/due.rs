use std::{
    collections::{BTreeSet, HashMap},
    ops::Bound,
};

use acteon_state::{BoundedStateScanPage, DueIndex, StateError, due};

/// Ordered deadlines plus a reverse lookup make reindex/remove logarithmic.
#[derive(Default)]
pub(super) struct DueEntries {
    ordered: BTreeSet<(i64, String)>,
    deadlines: HashMap<String, i64>,
}

impl DueEntries {
    pub(super) fn insert(&mut self, key: String, deadline: i64) {
        self.remove(&key);
        self.ordered.insert((deadline, key.clone()));
        self.deadlines.insert(key, deadline);
    }

    pub(super) fn remove(&mut self, key: &str) {
        if let Some(deadline) = self.deadlines.remove(key) {
            self.ordered.remove(&(deadline, key.to_owned()));
        }
    }

    pub(super) fn all_due(&self, now_ms: i64) -> Vec<String> {
        self.ordered
            .iter()
            .take_while(|(deadline, _)| *deadline <= now_ms)
            .map(|(_, key)| key.clone())
            .collect()
    }

    pub(super) fn page(
        &self,
        index: DueIndex,
        now_ms: i64,
        after: Option<&str>,
        limit: usize,
    ) -> Result<BoundedStateScanPage, StateError> {
        due::validate_limit(limit)?;
        let identity = format!("memory:{}", index.name());
        let position: Option<(i64, String)> = due::decode_position(after, &identity, now_ms)?;
        let lower = position.as_ref().map_or(Bound::Unbounded, Bound::Excluded);
        let candidates: Vec<_> = self
            .ordered
            .range((lower, Bound::Unbounded))
            .take(limit + 1)
            .cloned()
            .collect();
        let examined = candidates.len();
        let mut due: Vec<_> = candidates
            .into_iter()
            .take_while(|(deadline, _)| *deadline <= now_ms)
            .collect();
        let has_more = due.len() > limit;
        due.truncate(limit);
        let next_cursor = if has_more {
            Some(due::encode_position(
                due.last().expect("nonempty bounded page"),
                &identity,
                now_ms,
            )?)
        } else {
            None
        };
        Ok(BoundedStateScanPage {
            entries: due
                .into_iter()
                .map(|(deadline, key)| (key, deadline.to_string()))
                .collect(),
            next_cursor,
            examined,
            backend_requests: 0,
            index_migration: false,
        })
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.ordered.is_empty() && self.deadlines.is_empty()
    }
}
