use acteon_state::{BatchChange, BatchCondition, ConditionalMutation, StateError};
use chrono::{DateTime, Utc};

use super::PostgresStateStore;

#[allow(clippy::needless_pass_by_value)] // Adapter for Result::map_err.
fn backend(error: sqlx::Error) -> StateError {
    StateError::Backend(error.to_string())
}

impl PostgresStateStore {
    pub(super) async fn commit_batch(
        &self,
        batch: &[ConditionalMutation<'_>],
    ) -> Result<bool, StateError> {
        acteon_state::batch::validate_batch(batch)?;
        let mut ordered: Vec<_> = batch
            .iter()
            .map(|mutation| (mutation.key.canonical(), mutation))
            .collect();
        ordered.sort_by(|a, b| a.0.cmp(&b.0));
        let table = self.config.state_table();
        let mut tx = self.pool.begin().await.map_err(backend)?;
        let mut earliest_expiry: Option<DateTime<Utc>> = None;
        for (key, mutation) in &ordered {
            match mutation.condition {
                BatchCondition::Absent => {
                    // An absent predicate needs a lock too. Reserve the unique
                    // key inside this transaction, then replace/remove this
                    // invisible placeholder at commit. Concurrent ordinary
                    // inserts wait, including for Keep/Absent guards. A crash
                    // rolls the reservation back with the rest of the batch.
                    let result = sqlx::query(&format!(
                        "INSERT INTO {table} (key, value, version, expires_at) VALUES ($1, '', 1, NULL) \
                         ON CONFLICT (key) DO UPDATE SET value = '', version = 1, expires_at = NULL \
                         WHERE {table}.expires_at <= clock_timestamp()"
                    )).bind(key).execute(&mut *tx).await.map_err(backend)?;
                    if result.rows_affected() == 0 {
                        tx.rollback().await.map_err(backend)?;
                        return Ok(false);
                    }
                }
                BatchCondition::Matches { version, value } => {
                    let row: Option<(Option<DateTime<Utc>>,)> = sqlx::query_as(&format!(
                        "SELECT expires_at FROM {table} WHERE key = $1 AND version = $2 AND value = $3 \
                         AND (expires_at IS NULL OR expires_at > clock_timestamp()) FOR UPDATE"
                    )).bind(key).bind(i64::try_from(version).expect("validated version")).bind(value)
                        .fetch_optional(&mut *tx).await.map_err(backend)?;
                    let Some((expiry,)) = row else {
                        tx.rollback().await.map_err(backend)?;
                        return Ok(false);
                    };
                    if let Some(expiry) = expiry {
                        earliest_expiry =
                            Some(earliest_expiry.map_or(expiry, |previous| previous.min(expiry)));
                    }
                }
            }
        }
        for (key, mutation) in &ordered {
            match mutation.change {
                BatchChange::Keep
                    if matches!(mutation.condition, BatchCondition::Matches { .. }) => {}
                BatchChange::Keep | BatchChange::Delete => {
                    sqlx::query(&format!("DELETE FROM {table} WHERE key = $1"))
                        .bind(key)
                        .execute(&mut *tx)
                        .await
                        .map_err(backend)?;
                }
                BatchChange::Put(value) => {
                    let version = match mutation.condition {
                        BatchCondition::Absent => 1,
                        BatchCondition::Matches { version, .. } => version + 1,
                    };
                    sqlx::query(&format!("UPDATE {table} SET value = $2, version = $3, expires_at = NULL WHERE key = $1"))
                        .bind(key).bind(value).bind(i64::try_from(version).expect("validated version"))
                        .execute(&mut *tx).await.map_err(backend)?;
                }
            }
        }
        // A guard may expire while waiting for another key. Roll back all
        // staged effects unless every observed row remained live together.
        if let Some(expiry) = earliest_expiry {
            let live: bool = sqlx::query_scalar("SELECT $1 > clock_timestamp()")
                .bind(expiry)
                .fetch_one(&mut *tx)
                .await
                .map_err(backend)?;
            if !live {
                tx.rollback().await.map_err(backend)?;
                return Ok(false);
            }
        }
        tx.commit().await.map_err(backend)?;
        Ok(true)
    }
}
