use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use sqlx::PgPool;

use acteon_state::error::StateError;
use acteon_state::key::{KeyKind, StateKey};
use acteon_state::store::{BoundedStateScanPage, CasResult, StateScanPage, StateStore};

use crate::config::PostgresConfig;
use crate::migrations;
#[path = "batch.rs"]
mod batch;

/// Escape a literal key prefix for SQL `LIKE ... ESCAPE '!'`.
fn like_prefix(value: &str) -> String {
    format!(
        "{}%",
        value
            .replace('!', "!!")
            .replace('%', "!%")
            .replace('_', "!_")
    )
}

/// Build `PgConnectOptions` from a [`PostgresConfig`], applying SSL settings
/// when configured.
pub(crate) fn build_connect_options(
    config: &PostgresConfig,
) -> Result<sqlx::postgres::PgConnectOptions, StateError> {
    let mut options: sqlx::postgres::PgConnectOptions = config
        .url
        .parse()
        .map_err(|e: sqlx::Error| StateError::Connection(e.to_string()))?;

    if let Some(ref mode) = config.ssl_mode {
        let ssl_mode = match mode.as_str() {
            "disable" => sqlx::postgres::PgSslMode::Disable,
            "prefer" => sqlx::postgres::PgSslMode::Prefer,
            "require" => sqlx::postgres::PgSslMode::Require,
            "verify-ca" => sqlx::postgres::PgSslMode::VerifyCa,
            "verify-full" => sqlx::postgres::PgSslMode::VerifyFull,
            other => {
                return Err(StateError::Connection(format!("unknown ssl_mode: {other}")));
            }
        };
        options = options.ssl_mode(ssl_mode);
    }

    if let Some(ref path) = config.ssl_root_cert {
        options = options.ssl_root_cert(path);
    }

    if let Some(ref path) = config.ssl_cert {
        options = options.ssl_client_cert(path);
    }

    if let Some(ref path) = config.ssl_key {
        options = options.ssl_client_key(path);
    }

    Ok(options)
}

/// PostgreSQL-backed implementation of [`StateStore`].
///
/// Uses `sqlx::PgPool` for connection pooling. TTL is handled via an
/// `expires_at TIMESTAMPTZ` column: reads filter out expired rows with
/// `WHERE (expires_at IS NULL OR expires_at > NOW())`.
pub struct PostgresStateStore {
    pool: PgPool,
    config: Arc<PostgresConfig>,
}

impl PostgresStateStore {
    async fn delete_version(
        &self,
        key: &StateKey,
        expected_version: u64,
        expected_value: Option<&str>,
    ) -> Result<bool, StateError> {
        let Ok(version) = i64::try_from(expected_version) else {
            return Ok(false);
        };
        let table = self.config.state_table();
        let query = format!(
            "DELETE FROM {table} WHERE key = $1 AND version = $2 AND ($3::text IS NULL OR value = $3) AND (expires_at IS NULL OR expires_at > NOW())"
        );
        let result = sqlx::query(&query)
            .bind(key.canonical())
            .bind(version)
            .bind(expected_value)
            .execute(&self.pool)
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;
        Ok(result.rows_affected() > 0)
    }

    /// Create a new `PostgresStateStore` from the provided configuration.
    ///
    /// Connects to `PostgreSQL`, creates the connection pool, and runs
    /// migrations to ensure the required tables exist.
    ///
    /// # Errors
    ///
    /// Returns [`StateError::Connection`] if pool creation fails, or
    /// [`StateError::Backend`] if migrations fail.
    pub async fn new(config: PostgresConfig) -> Result<Self, StateError> {
        config.validate().map_err(StateError::Connection)?;
        let connect_options = build_connect_options(&config)?;
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(config.pool_size)
            .connect_with(connect_options)
            .await
            .map_err(|e| StateError::Connection(e.to_string()))?;

        migrations::run_migrations(&pool, &config)
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;

        Ok(Self {
            pool,
            config: Arc::new(config),
        })
    }

    /// Create a `PostgresStateStore` from an existing pool and config.
    ///
    /// This is useful for sharing a pool across the store and lock backends.
    /// Runs migrations on creation.
    ///
    /// # Errors
    ///
    /// Returns [`StateError::Backend`] if migrations fail.
    pub async fn from_pool(pool: PgPool, config: PostgresConfig) -> Result<Self, StateError> {
        migrations::run_migrations(&pool, &config)
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;

        Ok(Self {
            pool,
            config: Arc::new(config),
        })
    }

    /// Compute the `expires_at` timestamp from an optional TTL.
    fn expires_at_from_ttl(ttl: Option<Duration>) -> Option<chrono::DateTime<chrono::Utc>> {
        ttl.map(|d| chrono::Utc::now() + d)
    }
}

// Prefix upper bound in Unicode scalar / UTF-8 binary order. Canonical
// prefixes contain ':' separators, so at least one scalar has a successor.
fn prefix_end(prefix: &str) -> String {
    for (offset, character) in prefix.char_indices().rev() {
        if let Some(next) = ((u32::from(character) + 1)..=0x0010_ffff).find_map(char::from_u32) {
            let mut end = prefix[..offset].to_owned();
            end.push(next);
            return end;
        }
    }
    unreachable!("canonical scope prefixes contain separators")
}

fn bounded_page(mut rows: Vec<(String, String, bool)>, limit: usize) -> BoundedStateScanPage {
    let examined = rows.len();
    let has_more = examined > limit;
    rows.truncate(limit);
    let next_cursor = has_more.then(|| rows[rows.len() - 1].0.clone());
    let entries = rows
        .into_iter()
        .filter(|(_, _, live)| *live)
        .map(|(key, value, _)| (key, value))
        .collect();
    BoundedStateScanPage {
        entries,
        next_cursor,
        examined,
        backend_requests: 1,
        index_migration: false,
    }
}

#[async_trait]
impl StateStore for PostgresStateStore {
    async fn conditional_batch(
        &self,
        batch: &[acteon_state::ConditionalMutation<'_>],
    ) -> Result<bool, StateError> {
        self.commit_batch(batch).await
    }

    async fn delete_with_receipt(
        &self,
        request: acteon_state::DeleteWithReceipt<'_>,
    ) -> Result<bool, StateError> {
        request.validate()?;
        let fence = request.fence.unwrap_or(request.guard);
        let (Ok(target_version), Ok(guard_version), Ok(fence_version)) = (
            i64::try_from(request.target.version),
            i64::try_from(request.guard.version),
            i64::try_from(fence.version),
        ) else {
            return Ok(false);
        };
        let table = self.config.state_table();
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;
        // Stable lock ordering also handles reversed target/guard requests.
        let locked: Vec<(String, String, i64)> = sqlx::query_as(&format!(
            "SELECT key, value, version FROM {table} WHERE key IN ($1, $2, $3) \
             AND (expires_at IS NULL OR expires_at > clock_timestamp()) ORDER BY key FOR UPDATE"
        ))
        .bind(request.target.key.canonical())
        .bind(request.guard.key.canonical())
        .bind(fence.key.canonical())
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| StateError::Backend(e.to_string()))?;
        if ![request.target, request.guard, fence]
            .iter()
            .all(|observed| {
                locked.iter().any(|(key, value, version)| {
                    key == &observed.key.canonical()
                        && value == observed.value
                        && u64::try_from(*version).ok() == Some(observed.version)
                })
            })
        {
            tx.rollback()
                .await
                .map_err(|e| StateError::Backend(e.to_string()))?;
            return Ok(false);
        }
        let inserted = sqlx::query(&format!(
            "INSERT INTO {table} (key, value, version, expires_at) VALUES ($1, $2, 1, NULL) \
             ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = 1, expires_at = NULL \
             WHERE {table}.expires_at <= clock_timestamp()"
        )).bind(request.receipt_key.canonical()).bind(request.receipt_value)
            .execute(&mut *tx).await.map_err(|e| StateError::Backend(e.to_string()))?;
        if inserted.rows_affected() == 0 {
            tx.rollback()
                .await
                .map_err(|e| StateError::Backend(e.to_string()))?;
            return Ok(false);
        }
        // Recheck TTL after any wait for a concurrent receipt insertion. The
        // Row locks retain all value/version fences until commit.
        let deleted = sqlx::query(&format!(
            "DELETE FROM {table} WHERE key = $1 AND version = $2 AND value = $3 \
             AND (expires_at IS NULL OR expires_at > clock_timestamp()) \
             AND EXISTS (SELECT 1 FROM {table} WHERE key = $4 AND version = $5 AND value = $6 \
             AND (expires_at IS NULL OR expires_at > clock_timestamp())) \
             AND EXISTS (SELECT 1 FROM {table} WHERE key = $7 AND version = $8 AND value = $9 \
             AND (expires_at IS NULL OR expires_at > clock_timestamp()))"
        ))
        .bind(request.target.key.canonical())
        .bind(target_version)
        .bind(request.target.value)
        .bind(request.guard.key.canonical())
        .bind(guard_version)
        .bind(request.guard.value)
        .bind(fence.key.canonical())
        .bind(fence_version)
        .bind(fence.value)
        .execute(&mut *tx)
        .await
        .map_err(|e| StateError::Backend(e.to_string()))?;
        if deleted.rows_affected() == 0 {
            tx.rollback()
                .await
                .map_err(|e| StateError::Backend(e.to_string()))?;
            return Ok(false);
        }
        tx.commit()
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;
        Ok(true)
    }

    async fn scan_due_page_bounded(
        &self,
        index: acteon_state::DueIndex,
        now_ms: i64,
        after: Option<&str>,
        limit: usize,
    ) -> Result<BoundedStateScanPage, StateError> {
        use acteon_state::{DueIndex, due};
        due::validate_limit(limit)?;
        let (table, column) = match index {
            DueIndex::Timeout => (self.config.timeout_index_table(), "expires_at_ms"),
            DueIndex::ChainReady => (self.config.chain_ready_index_table(), "ready_at_ms"),
        };
        let identity = format!("postgres:{table}");
        let position: Option<(i64, String)> = due::decode_position(after, &identity, now_ms)?;
        let (deadline, key) = position.unwrap_or((i64::MIN, String::new()));
        let query = format!(
            "SELECT {column}, key FROM {table} WHERE {column} <= $1 AND ({column}, key COLLATE \"C\") > ($2, $3 COLLATE \"C\") ORDER BY {column}, key COLLATE \"C\" LIMIT $4"
        );
        let mut entries: Vec<(i64, String)> = sqlx::query_as(&query)
            .bind(now_ms)
            .bind(deadline)
            .bind(key)
            .bind(i64::try_from(limit + 1).expect("validated page limit"))
            .fetch_all(&self.pool)
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;
        let examined = entries.len();
        let has_more = entries.len() > limit;
        entries.truncate(limit);
        let next_cursor = if has_more {
            Some(due::encode_position(
                entries.last().expect("nonempty bounded page"),
                &identity,
                now_ms,
            )?)
        } else {
            None
        };
        Ok(BoundedStateScanPage {
            entries: entries
                .into_iter()
                .map(|(deadline, key)| (key, deadline.to_string()))
                .collect(),
            next_cursor,
            examined,
            backend_requests: 1,
            index_migration: false,
        })
    }

    async fn scan_keys_page_bounded(
        &self,
        namespace: &str,
        tenant: &str,
        kind: KeyKind,
        prefix: Option<&str>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<BoundedStateScanPage, StateError> {
        if !(1..=1_000).contains(&limit) {
            return Err(StateError::Backend("invalid state scan page limit".into()));
        }
        let prefix = format!("{namespace}:{tenant}:{kind}:{}", prefix.unwrap_or_default());
        if after.is_some_and(|cursor| !cursor.starts_with(&prefix)) {
            return Err(StateError::Backend("invalid state scan page cursor".into()));
        }
        let table = self.config.state_table();
        let query = format!(
            "SELECT key, value, (expires_at IS NULL OR expires_at > NOW()) AS live \
             FROM {table} WHERE key COLLATE \"C\" >= $1 AND key COLLATE \"C\" < $2 \
             AND key COLLATE \"C\" > $3 ORDER BY key COLLATE \"C\" ASC LIMIT $4"
        );
        let rows = sqlx::query_as(&query)
            .bind(&prefix)
            .bind(prefix_end(&prefix))
            .bind(after.unwrap_or(""))
            .bind(i64::try_from(limit + 1).expect("validated page limit"))
            .fetch_all(&self.pool)
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;
        Ok(bounded_page(rows, limit))
    }

    async fn scan_keys_by_kind_page_bounded(
        &self,
        kind: KeyKind,
        after: Option<&str>,
        limit: usize,
    ) -> Result<BoundedStateScanPage, StateError> {
        if !(1..=1_000).contains(&limit) {
            return Err(StateError::Backend("invalid state scan page limit".into()));
        }
        if after.is_some_and(|cursor| !cursor.contains(&format!(":{kind}:"))) {
            return Err(StateError::Backend("invalid state scan page cursor".into()));
        }
        let table = self.config.state_table();
        let query = format!(
            "SELECT key, value, (expires_at IS NULL OR expires_at > NOW()) AS live \
             FROM {table} WHERE split_part(key, ':', 3) COLLATE \"C\" = $1 \
             AND key COLLATE \"C\" > $2 ORDER BY key COLLATE \"C\" ASC LIMIT $3"
        );
        let rows = sqlx::query_as(&query)
            .bind(kind.to_string())
            .bind(after.unwrap_or(""))
            .bind(i64::try_from(limit + 1).expect("validated page limit"))
            .fetch_all(&self.pool)
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;
        Ok(bounded_page(rows, limit))
    }

    async fn check_and_set(
        &self,
        key: &StateKey,
        value: &str,
        ttl: Option<Duration>,
    ) -> Result<bool, StateError> {
        let canonical = key.canonical();
        let expires_at = Self::expires_at_from_ttl(ttl);
        let table = self.config.state_table();

        // First, delete any expired row for this key so the INSERT can succeed.
        let delete_expired = format!(
            "DELETE FROM {table} WHERE key = $1 AND expires_at IS NOT NULL AND expires_at <= NOW()"
        );
        sqlx::query(&delete_expired)
            .bind(&canonical)
            .execute(&self.pool)
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;

        // INSERT ... ON CONFLICT DO NOTHING: only inserts if the key is absent.
        let query = format!(
            "INSERT INTO {table} (key, value, version, expires_at) \
             VALUES ($1, $2, 1, $3) \
             ON CONFLICT (key) DO NOTHING"
        );

        let result = sqlx::query(&query)
            .bind(&canonical)
            .bind(value)
            .bind(expires_at)
            .execute(&self.pool)
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;

        Ok(result.rows_affected() > 0)
    }

    async fn get(&self, key: &StateKey) -> Result<Option<String>, StateError> {
        let canonical = key.canonical();
        let table = self.config.state_table();

        let query = format!(
            "SELECT value FROM {table} \
             WHERE key = $1 AND (expires_at IS NULL OR expires_at > NOW())"
        );

        let row: Option<(String,)> = sqlx::query_as(&query)
            .bind(&canonical)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;

        Ok(row.map(|(v,)| v))
    }

    async fn get_versioned(&self, key: &StateKey) -> Result<Option<(String, u64)>, StateError> {
        let canonical = key.canonical();
        let table = self.config.state_table();
        let query = format!(
            "SELECT value, version FROM {table} \
             WHERE key = $1 AND (expires_at IS NULL OR expires_at > NOW())"
        );
        let row: Option<(String, i64)> = sqlx::query_as(&query)
            .bind(&canonical)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;
        Ok(row.map(|(v, ver)| (v, u64::try_from(ver).unwrap_or(0))))
    }

    async fn set(
        &self,
        key: &StateKey,
        value: &str,
        ttl: Option<Duration>,
    ) -> Result<(), StateError> {
        let canonical = key.canonical();
        let expires_at = Self::expires_at_from_ttl(ttl);
        let table = self.config.state_table();

        let query = format!(
            "INSERT INTO {table} (key, value, version, expires_at) \
             VALUES ($1, $2, 1, $3) \
             ON CONFLICT (key) DO UPDATE \
             SET value = EXCLUDED.value, \
                 version = {table}.version + 1, \
                 expires_at = EXCLUDED.expires_at"
        );

        sqlx::query(&query)
            .bind(&canonical)
            .bind(value)
            .bind(expires_at)
            .execute(&self.pool)
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;

        Ok(())
    }

    async fn delete(&self, key: &StateKey) -> Result<bool, StateError> {
        let canonical = key.canonical();
        let table = self.config.state_table();

        // Only delete non-expired rows so that deleting an expired key returns false.
        let query = format!(
            "DELETE FROM {table} \
             WHERE key = $1 AND (expires_at IS NULL OR expires_at > NOW())"
        );

        let result = sqlx::query(&query)
            .bind(&canonical)
            .execute(&self.pool)
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;

        Ok(result.rows_affected() > 0)
    }

    async fn compare_and_delete(
        &self,
        key: &StateKey,
        expected_version: u64,
    ) -> Result<bool, StateError> {
        self.delete_version(key, expected_version, None).await
    }

    async fn compare_and_delete_value(
        &self,
        key: &StateKey,
        expected_version: u64,
        expected_value: &str,
    ) -> Result<bool, StateError> {
        self.delete_version(key, expected_version, Some(expected_value))
            .await
    }

    async fn increment(
        &self,
        key: &StateKey,
        delta: i64,
        ttl: Option<Duration>,
    ) -> Result<i64, StateError> {
        let canonical = key.canonical();
        let expires_at = Self::expires_at_from_ttl(ttl);
        let table = self.config.state_table();

        // Delete expired row first so the counter starts fresh.
        let delete_expired = format!(
            "DELETE FROM {table} WHERE key = $1 AND expires_at IS NOT NULL AND expires_at <= NOW()"
        );
        sqlx::query(&delete_expired)
            .bind(&canonical)
            .execute(&self.pool)
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;

        // Upsert: insert with delta as the initial value, or update by adding delta.
        let query = format!(
            "INSERT INTO {table} (key, value, version, expires_at) \
             VALUES ($1, $2::text, 1, $3) \
             ON CONFLICT (key) DO UPDATE \
             SET value = ({table}.value::bigint + $2)::text, \
                 version = {table}.version + 1, \
                 expires_at = COALESCE(EXCLUDED.expires_at, {table}.expires_at) \
             RETURNING value"
        );

        let row: (String,) = sqlx::query_as(&query)
            .bind(&canonical)
            .bind(delta)
            .bind(expires_at)
            .fetch_one(&self.pool)
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;

        row.0
            .parse::<i64>()
            .map_err(|e| StateError::Serialization(e.to_string()))
    }

    async fn compare_and_swap(
        &self,
        key: &StateKey,
        expected_version: u64,
        new_value: &str,
        ttl: Option<Duration>,
    ) -> Result<CasResult, StateError> {
        let canonical = key.canonical();
        let expires_at = Self::expires_at_from_ttl(ttl);
        let table = self.config.state_table();
        let expected_version = i64::try_from(expected_version).unwrap_or(i64::MAX);

        // First, read the current row (only non-expired).
        let select_query = format!(
            "SELECT value, version FROM {table} \
             WHERE key = $1 AND (expires_at IS NULL OR expires_at > NOW())"
        );

        let current: Option<(String, i64)> = sqlx::query_as(&select_query)
            .bind(&canonical)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;

        let Some((current_value, current_version)) = current else {
            return Ok(CasResult::Conflict {
                current_value: None,
                current_version: 0,
            });
        };

        if current_version != expected_version {
            return Ok(CasResult::Conflict {
                current_value: Some(current_value),
                current_version: u64::try_from(current_version).unwrap_or(0),
            });
        }

        // Conditional update: only succeed if version still matches.
        let update_query = format!(
            "UPDATE {table} \
             SET value = $1, version = version + 1, expires_at = $2 \
             WHERE key = $3 AND version = $4"
        );

        let result = sqlx::query(&update_query)
            .bind(new_value)
            .bind(expires_at)
            .bind(&canonical)
            .bind(expected_version)
            .execute(&self.pool)
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;

        if result.rows_affected() > 0 {
            Ok(CasResult::Ok)
        } else {
            // Concurrent modification occurred between our SELECT and UPDATE.
            // Re-read the current state for the conflict response.
            let current: Option<(String, i64)> = sqlx::query_as(&select_query)
                .bind(&canonical)
                .fetch_optional(&self.pool)
                .await
                .map_err(|e| StateError::Backend(e.to_string()))?;

            match current {
                Some((val, ver)) => Ok(CasResult::Conflict {
                    current_value: Some(val),
                    current_version: u64::try_from(ver).unwrap_or(0),
                }),
                None => Ok(CasResult::Conflict {
                    current_value: None,
                    current_version: 0,
                }),
            }
        }
    }

    async fn scan_keys(
        &self,
        namespace: &str,
        tenant: &str,
        kind: KeyKind,
        prefix: Option<&str>,
    ) -> Result<Vec<(String, String)>, StateError> {
        let table = self.config.state_table();
        let key_prefix = format!("{namespace}:{tenant}:{kind}:{}", prefix.unwrap_or(""));
        let pattern = like_prefix(&key_prefix);

        let query = format!(
            "SELECT key, value FROM {table} \
             WHERE key LIKE $1 ESCAPE '!' AND (expires_at IS NULL OR expires_at > NOW())"
        );

        let rows: Vec<(String, String)> = sqlx::query_as(&query)
            .bind(&pattern)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;

        Ok(rows)
    }

    async fn scan_keys_page(
        &self,
        namespace: &str,
        tenant: &str,
        kind: KeyKind,
        prefix: Option<&str>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<StateScanPage, StateError> {
        if !(1..=1_000).contains(&limit) {
            return Err(StateError::Backend("invalid state scan page limit".into()));
        }
        let canonical_prefix = match prefix {
            Some(prefix) => format!("{namespace}:{tenant}:{kind}:{prefix}"),
            None => format!("{namespace}:{tenant}:{kind}:"),
        };
        if after.is_some_and(|cursor| !cursor.starts_with(&canonical_prefix)) {
            return Err(StateError::Backend("invalid state scan page cursor".into()));
        }
        let table = self.config.state_table();
        let pattern = like_prefix(&canonical_prefix);
        let query = format!(
            "SELECT key, value FROM {table} \
             WHERE key LIKE $1 ESCAPE '!' AND key > $2 \
             AND (expires_at IS NULL OR expires_at > NOW()) \
             ORDER BY key ASC LIMIT $3"
        );
        let fetch = i64::try_from(limit + 1)
            .map_err(|_| StateError::Backend("invalid state scan page limit".into()))?;
        let mut entries: Vec<(String, String)> = sqlx::query_as(&query)
            .bind(&pattern)
            .bind(after.unwrap_or(""))
            .bind(fetch)
            .fetch_all(&self.pool)
            .await
            .map_err(|error| StateError::Backend(error.to_string()))?;
        let has_more = entries.len() > limit;
        entries.truncate(limit);
        let next_cursor = has_more.then(|| entries[entries.len() - 1].0.clone());
        Ok(StateScanPage {
            entries,
            next_cursor,
        })
    }

    async fn scan_keys_by_kind(&self, kind: KeyKind) -> Result<Vec<(String, String)>, StateError> {
        let table = self.config.state_table();
        let query = format!(
            "SELECT key, value FROM {table} \
             WHERE split_part(key, ':', 3) = $1 AND (expires_at IS NULL OR expires_at > NOW())"
        );

        let rows: Vec<(String, String)> = sqlx::query_as(&query)
            .bind(kind.as_str())
            .fetch_all(&self.pool)
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;

        Ok(rows)
    }

    async fn scan_keys_by_kind_page(
        &self,
        kind: KeyKind,
        after: Option<&str>,
        limit: usize,
    ) -> Result<StateScanPage, StateError> {
        if !(1..=1_000).contains(&limit) {
            return Err(StateError::Backend("invalid state scan page limit".into()));
        }
        let kind = kind.to_string();
        let marker = format!(":{kind}:");
        if after.is_some_and(|cursor| !cursor.contains(&marker)) {
            return Err(StateError::Backend("invalid state scan page cursor".into()));
        }
        let table = self.config.state_table();
        let query = format!(
            "SELECT key, value FROM {table} \
             WHERE split_part(key, ':', 3) = $1 AND key > $2 \
             AND (expires_at IS NULL OR expires_at > NOW()) \
             ORDER BY key ASC LIMIT $3"
        );
        let fetch = i64::try_from(limit + 1)
            .map_err(|_| StateError::Backend("invalid state scan page limit".into()))?;
        let mut entries: Vec<(String, String)> = sqlx::query_as(&query)
            .bind(&kind)
            .bind(after.unwrap_or(""))
            .bind(fetch)
            .fetch_all(&self.pool)
            .await
            .map_err(|error| StateError::Backend(error.to_string()))?;
        let has_more = entries.len() > limit;
        entries.truncate(limit);
        let next_cursor = has_more.then(|| entries[entries.len() - 1].0.clone());
        Ok(StateScanPage {
            entries,
            next_cursor,
        })
    }

    async fn index_timeout(&self, key: &StateKey, expires_at_ms: i64) -> Result<(), StateError> {
        let canonical = key.canonical();
        let table = self.config.timeout_index_table();

        // UPSERT: insert or update on conflict
        let query = format!(
            "INSERT INTO {table} (key, expires_at_ms) VALUES ($1, $2) \
             ON CONFLICT (key) DO UPDATE SET expires_at_ms = $2"
        );

        sqlx::query(&query)
            .bind(&canonical)
            .bind(expires_at_ms)
            .execute(&self.pool)
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;

        Ok(())
    }

    async fn remove_timeout_index(&self, key: &StateKey) -> Result<(), StateError> {
        let canonical = key.canonical();
        let table = self.config.timeout_index_table();

        let query = format!("DELETE FROM {table} WHERE key = $1");

        sqlx::query(&query)
            .bind(&canonical)
            .execute(&self.pool)
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;

        Ok(())
    }

    async fn get_expired_timeouts(&self, now_ms: i64) -> Result<Vec<String>, StateError> {
        let table = self.config.timeout_index_table();

        // Query using the index on expires_at_ms - O(log N + M)
        let query = format!("SELECT key FROM {table} WHERE expires_at_ms <= $1");

        let rows: Vec<(String,)> = sqlx::query_as(&query)
            .bind(now_ms)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;

        Ok(rows.into_iter().map(|(k,)| k).collect())
    }

    async fn index_chain_ready(&self, key: &StateKey, ready_at_ms: i64) -> Result<(), StateError> {
        let canonical = key.canonical();
        let table = self.config.chain_ready_index_table();

        let query = format!(
            "INSERT INTO {table} (key, ready_at_ms) VALUES ($1, $2) \
             ON CONFLICT (key) DO UPDATE SET ready_at_ms = $2"
        );

        sqlx::query(&query)
            .bind(&canonical)
            .bind(ready_at_ms)
            .execute(&self.pool)
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;

        Ok(())
    }

    async fn remove_chain_ready_index(&self, key: &StateKey) -> Result<(), StateError> {
        let canonical = key.canonical();
        let table = self.config.chain_ready_index_table();

        let query = format!("DELETE FROM {table} WHERE key = $1");

        sqlx::query(&query)
            .bind(&canonical)
            .execute(&self.pool)
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;

        Ok(())
    }

    async fn get_ready_chains(&self, now_ms: i64) -> Result<Vec<String>, StateError> {
        let table = self.config.chain_ready_index_table();

        let query = format!("SELECT key FROM {table} WHERE ready_at_ms <= $1");

        let rows: Vec<(String,)> = sqlx::query_as(&query)
            .bind(now_ms)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;

        Ok(rows.into_iter().map(|(k,)| k).collect())
    }
}

#[cfg(all(test, feature = "integration"))]
mod integration_tests {
    use super::*;

    fn test_config() -> PostgresConfig {
        PostgresConfig {
            url: std::env::var("DATABASE_URL")
                .unwrap_or_else(|_| "postgres://localhost:5432/acteon_test".to_string()),
            table_prefix: format!("test_{}_", uuid::Uuid::new_v4().simple()),
            ..PostgresConfig::default()
        }
    }

    #[tokio::test]
    async fn store_conformance() {
        let config = test_config();
        let store = PostgresStateStore::new(config)
            .await
            .expect("pool creation should succeed");
        acteon_state::testing::run_store_conformance_tests(&store)
            .await
            .expect("conformance tests should pass");
        acteon_state::testing::run_bounded_scan_conformance_tests(&store)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn due_index_migration_preserves_entries_and_uses_ordered_seeks() {
        let config = test_config();
        let store = PostgresStateStore::new(config.clone()).await.unwrap();
        let old_timeout = format!("{}_expires_at_idx", config.table_prefix);
        let old_ready = format!("{}chain_ready_at_idx", config.table_prefix);
        for (name, table, column) in [
            (&old_timeout, config.timeout_index_table(), "expires_at_ms"),
            (&old_ready, config.chain_ready_index_table(), "ready_at_ms"),
        ] {
            sqlx::query(&format!("CREATE INDEX {name} ON {table} ({column})"))
                .execute(&store.pool)
                .await
                .unwrap();
        }
        for number in 0..9 {
            let key = StateKey::new("ns", "tenant", KeyKind::State, format!("row-{number}"));
            store.index_timeout(&key, 1000).await.unwrap();
            store.index_chain_ready(&key, 1000).await.unwrap();
        }
        crate::migrations::run_migrations(&store.pool, &config)
            .await
            .unwrap();
        let old_count: (i64,) = sqlx::query_as(
            "SELECT count(*) FROM pg_indexes WHERE schemaname = $1 AND indexname IN ($2, $3)",
        )
        .bind(&config.schema)
        .bind(&old_timeout)
        .bind(&old_ready)
        .fetch_one(&store.pool)
        .await
        .unwrap();
        assert_eq!(old_count.0, 0);
        assert_eq!(store.get_expired_timeouts(1000).await.unwrap().len(), 9);
        assert_eq!(store.get_ready_chains(1000).await.unwrap().len(), 9);
        let mut transaction = store.pool.begin().await.unwrap();
        sqlx::query("SET LOCAL enable_seqscan = off")
            .execute(&mut *transaction)
            .await
            .unwrap();
        for (table, column) in [
            (config.timeout_index_table(), "expires_at_ms"),
            (config.chain_ready_index_table(), "ready_at_ms"),
        ] {
            let query = format!(
                "EXPLAIN SELECT {column}, key FROM {table} WHERE {column} <= 1000 AND ({column}, key COLLATE \"C\") > (0, '' COLLATE \"C\") ORDER BY {column}, key COLLATE \"C\" LIMIT 4"
            );
            let plan: Vec<(String,)> = sqlx::query_as(&query)
                .fetch_all(&mut *transaction)
                .await
                .unwrap();
            let text = plan
                .into_iter()
                .map(|row| row.0)
                .collect::<Vec<_>>()
                .join("\n");
            assert!(text.contains("due_key_idx"), "{text}");
            assert!(!text.contains("Sort"), "{text}");
        }
        transaction.rollback().await.unwrap();
    }

    #[tokio::test]
    async fn long_prefix_migrations_do_not_confuse_tables_with_truncated_index_names() {
        let config = PostgresConfig {
            table_prefix: format!("agent_continuation_{}_", uuid::Uuid::new_v4().simple()),
            ..test_config()
        };
        let writer = PostgresStateStore::new(config.clone()).await.unwrap();
        let key = StateKey::new("ns", "tenant", KeyKind::State, "retained");
        writer.set(&key, "retained", None).await.unwrap();
        writer.index_timeout(&key, 1000).await.unwrap();
        writer.index_chain_ready(&key, 1000).await.unwrap();
        let reader = PostgresStateStore::new(config.clone()).await.unwrap();
        assert_eq!(reader.get(&key).await.unwrap().as_deref(), Some("retained"));
        assert_eq!(
            reader.get_expired_timeouts(1000).await.unwrap(),
            vec![key.canonical()]
        );
        assert_eq!(
            reader.get_ready_chains(1000).await.unwrap(),
            vec![key.canonical()]
        );
        for suffix in [
            "state_kind_key_idx",
            "state_binary_key_idx",
            "state_kind_binary_key_idx",
            "timeout_due_key_idx",
            "chain_ready_due_key_idx",
        ] {
            let name = crate::migrations::index_name(&config, suffix);
            let count: (i64,) = sqlx::query_as(
                "SELECT count(*) FROM pg_indexes WHERE schemaname = $1 AND indexname = $2",
            )
            .bind(&config.schema)
            .bind(name)
            .fetch_one(&reader.pool)
            .await
            .unwrap();
            assert_eq!(count.0, 1, "each role must retain its own ordered index");
        }
    }

    #[tokio::test]
    async fn bounded_scan_stops_at_expired_candidates() {
        let store = PostgresStateStore::new(test_config()).await.unwrap();
        for number in 0..64 {
            store
                .set(
                    &StateKey::new(
                        "ns",
                        "tenant",
                        KeyKind::State,
                        format!("expired-{number:03}"),
                    ),
                    "expired",
                    Some(Duration::ZERO),
                )
                .await
                .unwrap();
        }
        store
            .set(
                &StateKey::new("ns", "tenant", KeyKind::State, "live"),
                "live",
                None,
            )
            .await
            .unwrap();
        for scoped in [true, false] {
            let page = if scoped {
                store
                    .scan_keys_page_bounded("ns", "tenant", KeyKind::State, None, None, 16)
                    .await
                    .unwrap()
            } else {
                store
                    .scan_keys_by_kind_page_bounded(KeyKind::State, None, 16)
                    .await
                    .unwrap()
            };
            assert!(page.entries.is_empty());
            assert!(page.next_cursor.is_some());
            assert_eq!(page.examined, 17);
            assert_eq!(page.backend_requests, 1);
        }
    }
}
