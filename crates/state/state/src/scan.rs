//! Cooperative traversal budgets for recovery. Rows are discovery hints: callers
//! must revalidate canonical state and authority before performing an effect.

use std::{collections::VecDeque, future::Future, time::Duration};

use tokio::time::Instant;

use crate::{BoundedStateScanPage, StateError};

/// Limits for one scheduling turn, independently of a complete traversal.
#[derive(Debug, Clone, Copy)]
pub struct ScanBudget {
    pub max_records: usize,
    pub max_pages: usize,
    pub page_size: usize,
    pub max_duration: Duration,
}

impl ScanBudget {
    pub fn validate(self) -> Result<(), StateError> {
        if self.max_records == 0
            || self.max_pages == 0
            || !(1..=1_000).contains(&self.page_size)
            || self.max_duration.is_zero()
        {
            return Err(StateError::Backend("invalid recovery scan budget".into()));
        }
        Ok(())
    }
}

/// Process-local progress for one fixed scan scope. Keep separate instances for
/// different scopes or kinds. Restart begins a new traversal; consumers must be
/// idempotent. Empty migration pages and partially consumed pages retain progress.
/// No cursor is inferred from a row key: backend continuation tokens stay opaque.
#[derive(Debug, Default)]
pub struct ScanProgress {
    after: Option<String>,
    pending: VecDeque<(String, String)>,
    complete: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanExhaustion {
    Records,
    Pages,
    Time,
}

/// Accounting for storage discovery, separate from domain repair/effect counts.
#[derive(Debug, Default, Clone, Copy)]
pub struct ScanStats {
    pub records: usize,
    pub examined: usize,
    pub pages: usize,
    pub backend_requests: usize,
    pub migration_pages: usize,
    pub traversal_complete: bool,
    pub exhausted: Option<ScanExhaustion>,
}

pub struct ScanTick<'a> {
    progress: &'a mut ScanProgress,
    budget: ScanBudget,
    deadline: Instant,
    stats: ScanStats,
}

impl ScanProgress {
    /// Start another scheduling turn. Only a fully consumed traversal restarts.
    pub fn tick(&mut self, budget: ScanBudget) -> Result<ScanTick<'_>, StateError> {
        budget.validate()?;
        let deadline = Instant::now()
            .checked_add(budget.max_duration)
            .ok_or_else(|| StateError::Backend("recovery scan deadline overflows".into()))?;
        if self.complete && self.pending.is_empty() {
            self.complete = false;
            self.after = None;
        }
        Ok(ScanTick {
            progress: self,
            budget,
            deadline,
            stats: ScanStats::default(),
        })
    }
}

impl ScanTick<'_> {
    /// Use the same admission deadline when waiting for local worker capacity.
    #[must_use]
    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    #[must_use]
    pub fn stats(&self) -> ScanStats {
        ScanStats {
            traversal_complete: self.progress.complete && self.progress.pending.is_empty(),
            ..self.stats
        }
    }

    /// Admit the next row, fetching only bounded pages. Dropping this future
    /// while a page read is pending leaves its cursor unchanged. Callers can
    /// select cancellation around this method, then finish an admitted repair
    /// under its own existing effect/receipt protocol. The deadline stops new
    /// admissions and page reads; it never aborts an already admitted effect.
    pub async fn next<F, Fut>(
        &mut self,
        mut fetch: F,
    ) -> Result<Option<(String, String)>, StateError>
    where
        F: FnMut(Option<String>, usize) -> Fut,
        Fut: Future<Output = Result<BoundedStateScanPage, StateError>>,
    {
        loop {
            if self.progress.complete && self.progress.pending.is_empty() {
                self.stats.traversal_complete = true;
                return Ok(None);
            }
            if Instant::now() >= self.deadline {
                self.stats.exhausted = Some(ScanExhaustion::Time);
                return Ok(None);
            }
            if self.stats.records >= self.budget.max_records {
                self.stats.exhausted = Some(ScanExhaustion::Records);
                return Ok(None);
            }
            if let Some(row) = self.progress.pending.pop_front() {
                self.stats.records += 1;
                return Ok(Some(row));
            }
            // Charge stale/expired candidates and Redis migration overshoot too.
            if self.stats.examined >= self.budget.max_records {
                self.stats.exhausted = Some(ScanExhaustion::Records);
                return Ok(None);
            }
            if self.stats.pages >= self.budget.max_pages {
                self.stats.exhausted = Some(ScanExhaustion::Pages);
                return Ok(None);
            }
            let limit = self
                .budget
                .page_size
                .min(self.budget.max_records - self.stats.examined);
            self.stats.pages += 1;
            let read = fetch(self.progress.after.clone(), limit);
            let page = if let Ok(result) = tokio::time::timeout_at(self.deadline, read).await {
                result?
            } else {
                self.stats.exhausted = Some(ScanExhaustion::Time);
                return Ok(None);
            };
            self.stats.examined = self.stats.examined.saturating_add(page.examined);
            self.stats.backend_requests = self
                .stats
                .backend_requests
                .saturating_add(page.backend_requests);
            self.stats.migration_pages += usize::from(page.index_migration);
            self.progress.complete = page.next_cursor.is_none();
            self.progress.after = page.next_cursor;
            self.progress.pending = page.entries.into();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn budget() -> ScanBudget {
        ScanBudget {
            max_records: 5,
            max_pages: 2,
            page_size: 5,
            max_duration: Duration::from_secs(1),
        }
    }

    fn page(rows: &[&str], cursor: Option<&str>) -> BoundedStateScanPage {
        BoundedStateScanPage {
            entries: rows
                .iter()
                .map(|row| ((*row).into(), "hint".into()))
                .collect(),
            next_cursor: cursor.map(str::to_owned),
            examined: rows.len(),
            backend_requests: 1,
            index_migration: false,
        }
    }

    #[tokio::test]
    async fn partial_page_survives_turn_end_and_opaque_cursor_is_preserved() {
        let mut progress = ScanProgress::default();
        {
            let mut tick = progress.tick(budget()).unwrap();
            let first = tick
                .next(|after, _| async move {
                    assert!(after.is_none());
                    Ok(page(&["a", "b", "c"], Some("opaque-token")))
                })
                .await
                .unwrap()
                .unwrap();
            assert_eq!(first.0, "a");
        }
        let mut tick = progress.tick(budget()).unwrap();
        for expected in ["b", "c"] {
            let row = tick
                .next(|_, _| async { panic!("must drain retained page") })
                .await
                .unwrap()
                .unwrap();
            assert_eq!(row.0, expected);
        }
        let row = tick
            .next(|after, _| async move {
                assert_eq!(after.as_deref(), Some("opaque-token"));
                Ok(page(&["d"], None))
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.0, "d");
        assert!(
            tick.next(|_, _| async { panic!("traversal complete") })
                .await
                .unwrap()
                .is_none()
        );
        assert!(tick.stats().traversal_complete);
    }

    #[tokio::test]
    async fn empty_migration_pages_are_bounded_and_resumed() {
        let mut progress = ScanProgress::default();
        let mut calls = 0;
        {
            let mut tick = progress.tick(budget()).unwrap();
            assert!(
                tick.next(|after, _| {
                    calls += 1;
                    assert_eq!(after, (calls > 1).then(|| (calls - 1).to_string()));
                    let mut result = page(&[], Some(&calls.to_string()));
                    result.index_migration = true;
                    async { Ok(result) }
                })
                .await
                .unwrap()
                .is_none()
            );
            assert_eq!(tick.stats().exhausted, Some(ScanExhaustion::Pages));
            assert_eq!(tick.stats().migration_pages, 2);
        }
        let mut tick = progress.tick(budget()).unwrap();
        assert!(
            tick.next(|after, _| async move {
                assert_eq!(after.as_deref(), Some("2"));
                Ok(page(&[], None))
            })
            .await
            .unwrap()
            .is_none()
        );
        assert!(tick.stats().traversal_complete);
    }

    #[tokio::test]
    async fn migration_overshoot_is_charged_without_another_page() {
        let mut progress = ScanProgress::default();
        let mut tick = progress.tick(budget()).unwrap();
        assert!(
            tick.next(|_, _| async {
                let mut result = page(&[], Some("resume"));
                result.examined = 100;
                result.index_migration = true;
                Ok(result)
            })
            .await
            .unwrap()
            .is_none()
        );
        assert_eq!(tick.stats().pages, 1);
        assert_eq!(tick.stats().examined, 100);
        assert_eq!(tick.stats().exhausted, Some(ScanExhaustion::Records));
    }

    #[tokio::test]
    async fn cancelled_read_retains_cursor_and_smaller_next_budget_retains_rows() {
        let mut progress = ScanProgress::default();
        let reached = tokio::sync::Notify::new();
        {
            let mut tick = progress.tick(budget()).unwrap();
            tokio::select! {
                result = tick.next(|_, _| async {
                    reached.notify_one();
                    std::future::pending().await
                }) => panic!("read should remain pending: {result:?}"),
                () = reached.notified() => {},
            }
        }
        {
            let mut tick = progress.tick(budget()).unwrap();
            assert_eq!(
                tick.next(|after, _| async move {
                    assert!(after.is_none(), "cancelled page was not committed");
                    Ok(page(&["a", "b", "c", "d"], None))
                })
                .await
                .unwrap()
                .unwrap()
                .0,
                "a"
            );
        }
        {
            let mut tick = progress
                .tick(ScanBudget {
                    max_records: 2,
                    ..budget()
                })
                .unwrap();
            for expected in ["b", "c"] {
                assert_eq!(
                    tick.next(|_, _| async { panic!("buffered") })
                        .await
                        .unwrap()
                        .unwrap()
                        .0,
                    expected
                );
            }
            assert!(
                tick.next(|_, _| async { panic!("budget exhausted") })
                    .await
                    .unwrap()
                    .is_none()
            );
            assert_eq!(tick.stats().exhausted, Some(ScanExhaustion::Records));
        }
        let mut tick = progress.tick(budget()).unwrap();
        assert_eq!(
            tick.next(|_, _| async { panic!("buffered") })
                .await
                .unwrap()
                .unwrap()
                .0,
            "d"
        );
    }

    #[tokio::test]
    async fn failed_read_retains_cursor_and_time_budget_stops_stalled_read() {
        let mut progress = ScanProgress::default();
        let short = ScanBudget {
            max_duration: Duration::from_millis(10),
            ..budget()
        };
        {
            let mut tick = progress.tick(short).unwrap();
            assert!(
                tick.next(|_, _| std::future::pending())
                    .await
                    .unwrap()
                    .is_none()
            );
            assert_eq!(tick.stats().exhausted, Some(ScanExhaustion::Time));
        }
        {
            let mut tick = progress.tick(budget()).unwrap();
            assert!(
                tick.next(|after, _| async move {
                    assert!(after.is_none());
                    Err(StateError::Backend("unavailable".into()))
                })
                .await
                .is_err()
            );
        }
        let mut tick = progress.tick(budget()).unwrap();
        assert!(
            tick.next(|after, _| async move {
                assert!(after.is_none());
                Ok(page(&[], None))
            })
            .await
            .unwrap()
            .is_none()
        );
    }
}
