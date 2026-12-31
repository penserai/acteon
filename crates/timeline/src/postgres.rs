//! Versioned `PostgreSQL` projection with fixed partial B-tree and GIN indexes.
//!
//! Timestamps are stored as signed 64-bit Unix nanoseconds (`BIGINT`) so
//! `occurredAt` range predicates and cursor pagination preserve the exact
//! nanosecond contract shared with `Elasticsearch` (`date_nanos`) and
//! `ClickHouse` (`DateTime64(9, 'UTC')`). Ordering columns use `COLLATE "C"`
//! so tuple comparisons match UTF-8 byte order independent of database locale.
use crate::{
    Error, Result, TimelineEvent, TimelinePage, TimelineQuery, TimelineScope, TimelineStore,
    predicate::Predicate,
    search::{PreparedQuery, SearchFields},
    store::Projection,
};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::{
    PgPool, Postgres, QueryBuilder, Row,
    postgres::{PgConnectOptions, PgPoolOptions, PgSslMode},
};

const DEFAULT_MAX_CONNECTIONS: u32 = 16;

/// Connection and schema configuration for [`PostgresTimelineStore`].
#[derive(Debug, Clone)]
pub struct PostgresTimelineConfig {
    /// `PostgreSQL` connection URL (e.g. `postgres://user:pass@localhost:5432/acteon`).
    pub url: String,
    /// Table name for timeline projections (must match `[A-Za-z_][A-Za-z0-9_]*`, max 63 bytes).
    pub table: String,
    /// Maximum pool connections (defaults to `16`).
    pub max_connections: u32,
    /// Optional SSL mode (`disable`, `prefer`, `require`, `verify-ca`, `verify-full`).
    pub ssl_mode: Option<String>,
    /// Optional path to CA certificate for server verification.
    pub ssl_root_cert: Option<String>,
    /// Optional path to client certificate for mTLS.
    pub ssl_cert: Option<String>,
    /// Optional path to client private key for mTLS.
    pub ssl_key: Option<String>,
}

impl PostgresTimelineConfig {
    /// Create a configuration with the given connection URL and projection table name.
    pub fn new(url: impl Into<String>, table: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            table: table.into(),
            max_connections: DEFAULT_MAX_CONNECTIONS,
            ssl_mode: None,
            ssl_root_cert: None,
            ssl_cert: None,
            ssl_key: None,
        }
    }

    #[must_use]
    pub fn with_max_connections(mut self, max_connections: u32) -> Self {
        self.max_connections = max_connections;
        self
    }

    #[must_use]
    pub fn with_ssl_mode(mut self, mode: impl Into<String>) -> Self {
        self.ssl_mode = Some(mode.into());
        self
    }

    #[must_use]
    pub fn with_ssl_root_cert(mut self, path: impl Into<String>) -> Self {
        self.ssl_root_cert = Some(path.into());
        self
    }

    #[must_use]
    pub fn with_ssl_cert(mut self, path: impl Into<String>) -> Self {
        self.ssl_cert = Some(path.into());
        self
    }

    #[must_use]
    pub fn with_ssl_key(mut self, path: impl Into<String>) -> Self {
        self.ssl_key = Some(path.into());
        self
    }
}

/// `PostgreSQL`-backed timeline projection store using `sqlx`.
pub struct PostgresTimelineStore {
    pool: PgPool,
    table: String,
}

fn validate_table_name(table: &str) -> Result<()> {
    let valid = !table.is_empty()
        && table.len() <= 63
        && table
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && table
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if !valid {
        return Err(Error::Invalid(
            "invalid timeline table: expected [A-Za-z_][A-Za-z0-9_]* (1..=63 bytes)".into(),
        ));
    }
    Ok(())
}

fn index_name(table: &str, suffix: &str) -> String {
    let direct = format!("idx_{table}_{suffix}");
    if direct.len() <= 63 {
        direct
    } else {
        let hash = crate::digest(&table);
        format!("idx_tl_{}_{suffix}", &hash[..16])
    }
}

fn build_connect_options(config: &PostgresTimelineConfig) -> Result<PgConnectOptions> {
    let mut options: PgConnectOptions = config.url.parse().map_err(|e: sqlx::Error| {
        Error::Invalid(format!("invalid PostgreSQL timeline URL: {e}"))
    })?;

    if let Some(ref mode) = config.ssl_mode {
        let ssl_mode = match mode.as_str() {
            "disable" => PgSslMode::Disable,
            "prefer" => PgSslMode::Prefer,
            "require" => PgSslMode::Require,
            "verify-ca" => PgSslMode::VerifyCa,
            "verify-full" => PgSslMode::VerifyFull,
            other => {
                return Err(Error::Invalid(format!(
                    "unknown PostgreSQL ssl_mode: {other}"
                )));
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

fn to_nanos(time: DateTime<Utc>) -> i64 {
    time.timestamp_nanos_opt().unwrap_or_else(|| {
        if time.timestamp() >= 0 {
            i64::MAX
        } else {
            i64::MIN
        }
    })
}

fn push_predicate<'a>(qb: &mut QueryBuilder<'a, Postgres>, predicate: &'a Predicate) {
    match predicate {
        Predicate::Constant(true) => {
            qb.push("TRUE");
        }
        Predicate::Constant(false) => {
            qb.push("FALSE");
        }
        Predicate::All(nodes) if nodes.is_empty() => {
            qb.push("TRUE");
        }
        Predicate::Any(nodes) if nodes.is_empty() => {
            qb.push("FALSE");
        }
        Predicate::All(nodes) => {
            qb.push("(");
            for (idx, node) in nodes.iter().enumerate() {
                if idx > 0 {
                    qb.push(" AND ");
                }
                push_predicate(qb, node);
            }
            qb.push(")");
        }
        Predicate::Any(nodes) => {
            qb.push("(");
            for (idx, node) in nodes.iter().enumerate() {
                if idx > 0 {
                    qb.push(" OR ");
                }
                push_predicate(qb, node);
            }
            qb.push(")");
        }
        Predicate::Not(node) => {
            qb.push("(NOT ");
            push_predicate(qb, node);
            qb.push(")");
        }
        Predicate::Term(field, value) => {
            let column = field.column();
            if field.is_array() {
                // `@>` uses PostgreSQL's GIN array_ops index directly.
                qb.push(column);
                qb.push(" @> ");
                qb.push_bind(vec![value.clone()]);
            } else {
                qb.push(column);
                qb.push(" = ");
                qb.push_bind(value.clone());
            }
        }
        Predicate::Time(op, value) => {
            qb.push("occurred_at_ns ");
            qb.push(op.sql());
            qb.push(" ");
            qb.push_bind(to_nanos(*value));
        }
    }
}

fn storage_err(err: &sqlx::Error) -> Error {
    Error::Storage(err.to_string())
}

impl PostgresTimelineStore {
    /// Connect to `PostgreSQL` using `config` and initialize the projection table and indexes.
    pub async fn new(config: &PostgresTimelineConfig) -> Result<Self> {
        validate_table_name(&config.table)?;
        if config.max_connections == 0 {
            return Err(Error::Invalid(
                "PostgreSQL max_connections must be at least 1".into(),
            ));
        }
        let connect_options = build_connect_options(config)?;
        let pool = PgPoolOptions::new()
            .max_connections(config.max_connections)
            .connect_with(connect_options)
            .await
            .map_err(|e| storage_err(&e))?;
        Self::from_pool(pool, &config.table).await
    }

    /// Initialize a store on an existing `PgPool`, ensuring the projection table and indexes exist.
    pub async fn from_pool(pool: PgPool, table: &str) -> Result<Self> {
        validate_table_name(table)?;
        let store = Self {
            pool,
            table: table.to_owned(),
        };
        store.migrate().await?;
        Ok(store)
    }

    /// Reference to the underlying `sqlx` connection pool.
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Table name backing this projection store.
    pub fn table(&self) -> &str {
        &self.table
    }

    async fn migrate(&self) -> Result<()> {
        let table = &self.table;
        let statements = [
            format!(
                r#"CREATE TABLE IF NOT EXISTS {table} (
                    namespace      TEXT COLLATE "C" NOT NULL,
                    tenant         TEXT COLLATE "C" NOT NULL,
                    source         TEXT COLLATE "C" NOT NULL,
                    event_id       TEXT COLLATE "C" NOT NULL,
                    revision       BIGINT           NOT NULL,
                    expires_at_ns  BIGINT           NOT NULL,
                    deleted        BOOLEAN          NOT NULL DEFAULT FALSE,
                    occurred_at_ns BIGINT           NOT NULL,
                    event_group    TEXT COLLATE "C" NOT NULL DEFAULT '',
                    event_type     TEXT COLLATE "C" NOT NULL DEFAULT '',
                    exact          TEXT[]           NOT NULL DEFAULT '{{}}',
                    paths          TEXT[]           NOT NULL DEFAULT '{{}}',
                    tokens         TEXT[]           NOT NULL DEFAULT '{{}}',
                    keyed_tokens   TEXT[]           NOT NULL DEFAULT '{{}}',
                    event_json     TEXT,
                    PRIMARY KEY (namespace, tenant, source, event_id)
                )"#
            ),
            format!(
                "CREATE INDEX IF NOT EXISTS {} ON {table} (namespace, tenant, occurred_at_ns, source, event_id) WHERE deleted = FALSE",
                index_name(table, "order")
            ),
            format!(
                "CREATE INDEX IF NOT EXISTS {} ON {table} (namespace, tenant, event_group, occurred_at_ns, source, event_id) WHERE deleted = FALSE",
                index_name(table, "group")
            ),
            format!(
                "CREATE INDEX IF NOT EXISTS {} ON {table} (expires_at_ns) WHERE deleted = FALSE",
                index_name(table, "expiry")
            ),
            format!(
                "CREATE INDEX IF NOT EXISTS {} ON {table} USING GIN (exact) WHERE deleted = FALSE",
                index_name(table, "exact")
            ),
            format!(
                "CREATE INDEX IF NOT EXISTS {} ON {table} USING GIN (paths) WHERE deleted = FALSE",
                index_name(table, "paths")
            ),
            format!(
                "CREATE INDEX IF NOT EXISTS {} ON {table} USING GIN (tokens) WHERE deleted = FALSE",
                index_name(table, "tokens")
            ),
            format!(
                "CREATE INDEX IF NOT EXISTS {} ON {table} USING GIN (keyed_tokens) WHERE deleted = FALSE",
                index_name(table, "keyed_tok")
            ),
        ];
        for sql in &statements {
            sqlx::query(sql)
                .execute(&self.pool)
                .await
                .map_err(|e| storage_err(&e))?;
        }
        Ok(())
    }
}

#[async_trait]
impl TimelineStore for PostgresTimelineStore {
    async fn apply(&self, p: &Projection) -> Result<()> {
        let revision = i64::try_from(p.revision).map_err(|_| {
            Error::Invalid("revision must fit in a positive signed 64-bit integer".into())
        })?;
        let fields = p
            .event
            .as_ref()
            .map(|e| SearchFields::from_event(&e.event))
            .transpose()?
            .unwrap_or_default();
        let expires_at_ns = to_nanos(p.expires_at);
        let deleted = p.event.is_none();
        let occurred_at_ns = to_nanos(
            p.event
                .as_ref()
                .map_or(p.expires_at, |e| e.event.occurred_at),
        );
        let event_group = p
            .event
            .as_ref()
            .map_or("", |e| e.event.event_group.as_str());
        let event_type = p.event.as_ref().map_or("", |e| e.event.event_type.as_str());
        let event_json = p.event.as_ref().map(serde_json::to_string).transpose()?;

        let sql = format!(
            "INSERT INTO {table} (
                namespace, tenant, source, event_id, revision,
                expires_at_ns, deleted, occurred_at_ns,
                event_group, event_type,
                exact, paths, tokens, keyed_tokens, event_json
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
            ON CONFLICT (namespace, tenant, source, event_id)
            DO UPDATE SET
                revision       = EXCLUDED.revision,
                expires_at_ns  = EXCLUDED.expires_at_ns,
                deleted        = EXCLUDED.deleted,
                occurred_at_ns = EXCLUDED.occurred_at_ns,
                event_group    = EXCLUDED.event_group,
                event_type     = EXCLUDED.event_type,
                exact          = EXCLUDED.exact,
                paths          = EXCLUDED.paths,
                tokens         = EXCLUDED.tokens,
                keyed_tokens   = EXCLUDED.keyed_tokens,
                event_json     = EXCLUDED.event_json
            WHERE {table}.revision < EXCLUDED.revision",
            table = self.table
        );

        sqlx::query(&sql)
            .bind(&p.scope.namespace)
            .bind(&p.scope.tenant)
            .bind(&p.source)
            .bind(&p.event_id)
            .bind(revision)
            .bind(expires_at_ns)
            .bind(deleted)
            .bind(occurred_at_ns)
            .bind(event_group)
            .bind(event_type)
            .bind(&fields.exact)
            .bind(&fields.paths)
            .bind(&fields.tokens)
            .bind(&fields.keyed_tokens)
            .bind(event_json)
            .execute(&self.pool)
            .await
            .map_err(|e| storage_err(&e))?;
        Ok(())
    }

    async fn get(
        &self,
        scope: &TimelineScope,
        source: &str,
        event_id: &str,
    ) -> Result<Option<TimelineEvent>> {
        let now_ns = to_nanos(Utc::now());
        let sql = format!(
            "SELECT event_json FROM {} \
             WHERE namespace = $1 AND tenant = $2 AND source = $3 AND event_id = $4 \
             AND deleted = FALSE AND expires_at_ns > $5 AND event_json IS NOT NULL \
             LIMIT 1",
            self.table
        );
        let row = sqlx::query(&sql)
            .bind(&scope.namespace)
            .bind(&scope.tenant)
            .bind(source)
            .bind(event_id)
            .bind(now_ns)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| storage_err(&e))?;
        row.map(|r| {
            let raw: String = r.try_get("event_json").map_err(|e| storage_err(&e))?;
            serde_json::from_str(&raw).map_err(Error::from)
        })
        .transpose()
    }

    async fn query(&self, scope: &TimelineScope, q: &TimelineQuery) -> Result<TimelinePage> {
        let prepared = PreparedQuery::new(scope, q)?;
        let now_ns = to_nanos(Utc::now());
        let limit_plus_one = i64::try_from(prepared.limit + 1)
            .map_err(|_| Error::Invalid("query limit overflow".into()))?;

        let mut qb: QueryBuilder<'_, Postgres> = QueryBuilder::new(format!(
            "SELECT event_json FROM {} WHERE namespace = ",
            self.table
        ));
        qb.push_bind(scope.namespace.clone());
        qb.push(" AND tenant = ");
        qb.push_bind(scope.tenant.clone());
        qb.push(" AND deleted = FALSE AND expires_at_ns > ");
        qb.push_bind(now_ns);
        qb.push(" AND event_json IS NOT NULL AND ");
        push_predicate(&mut qb, &prepared.predicate);

        if let Some(cursor) = &prepared.cursor {
            qb.push(" AND (occurred_at_ns, source, event_id) ");
            qb.push(if prepared.ascending { ">" } else { "<" });
            qb.push(" (");
            qb.push_bind(to_nanos(cursor.occurred_at));
            qb.push(", ");
            qb.push_bind(cursor.source.clone());
            qb.push(", ");
            qb.push_bind(cursor.event_id.clone());
            qb.push(")");
        }

        let dir = if prepared.ascending { "ASC" } else { "DESC" };
        qb.push(format!(
            " ORDER BY occurred_at_ns {dir}, source {dir}, event_id {dir} LIMIT "
        ));
        qb.push_bind(limit_plus_one);

        let rows = qb
            .build()
            .fetch_all(&self.pool)
            .await
            .map_err(|e| storage_err(&e))?;

        let events = rows
            .into_iter()
            .map(|r| {
                let raw: String = r.try_get("event_json").map_err(|e| storage_err(&e))?;
                serde_json::from_str(&raw).map_err(Error::from)
            })
            .collect::<Result<Vec<TimelineEvent>>>()?;

        Ok(prepared.page(events))
    }

    async fn cleanup(&self, now: DateTime<Utc>) -> Result<u64> {
        let now_ns = to_nanos(now);
        let sql = format!(
            "UPDATE {} \
             SET deleted = TRUE, \
                 event_json = NULL, \
                 exact = '{{}}', \
                 paths = '{{}}', \
                 tokens = '{{}}', \
                 keyed_tokens = '{{}}', \
                 event_group = '', \
                 event_type = '' \
             WHERE expires_at_ns <= $1 AND deleted = FALSE",
            self.table
        );
        let result = sqlx::query(&sql)
            .bind(now_ns)
            .execute(&self.pool)
            .await
            .map_err(|e| storage_err(&e))?;
        Ok(result.rows_affected())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::predicate::{Comparison, Field};
    use chrono::TimeZone;

    #[test]
    fn table_name_validation_rejects_unsafe_identifiers() {
        assert!(validate_table_name("acteon_timeline").is_ok());
        assert!(validate_table_name("_timeline_2").is_ok());
        assert!(validate_table_name(&"a".repeat(63)).is_ok());

        for invalid in [
            "",
            "1_starts_with_digit",
            "has-dash",
            "has space",
            "table; DROP TABLE users;--",
            "schema.table",
            &"a".repeat(64),
        ] {
            assert!(
                matches!(validate_table_name(invalid), Err(Error::Invalid(_))),
                "expected invalid table name: {invalid}"
            );
        }
    }

    #[test]
    fn index_names_stay_within_postgres_63_byte_limit() {
        assert_eq!(
            index_name("acteon_timeline", "keyed_tok"),
            "idx_acteon_timeline_keyed_tok"
        );
        let long_a = format!("timeline_test_{}", "a".repeat(49));
        let long_b = format!("timeline_test_{}", "b".repeat(49));
        let idx_a = index_name(&long_a, "keyed_tok");
        let idx_b = index_name(&long_b, "keyed_tok");
        assert!(idx_a.len() <= 63);
        assert!(idx_b.len() <= 63);
        assert_ne!(idx_a, idx_b);
    }

    #[test]
    fn connect_options_validate_ssl_modes_and_urls() {
        for mode in ["disable", "prefer", "require", "verify-ca", "verify-full"] {
            let cfg = PostgresTimelineConfig::new("postgres://user:pass@localhost/db", "t")
                .with_ssl_mode(mode)
                .with_max_connections(8);
            assert!(build_connect_options(&cfg).is_ok(), "mode {mode}");
        }
        let bad_mode = PostgresTimelineConfig::new("postgres://user:pass@localhost/db", "t")
            .with_ssl_mode("invalid-mode");
        assert!(matches!(
            build_connect_options(&bad_mode),
            Err(Error::Invalid(_))
        ));
        let bad_url = PostgresTimelineConfig::new("not a url", "t");
        assert!(matches!(
            build_connect_options(&bad_url),
            Err(Error::Invalid(_))
        ));
    }

    #[test]
    fn nanosecond_conversion_preserves_sub_microsecond_resolution() {
        let t0 = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let t1 = t0 + chrono::Duration::nanoseconds(1);
        assert_eq!(to_nanos(t1) - to_nanos(t0), 1);
    }

    #[test]
    fn predicate_sql_uses_gin_contains_for_arrays_and_equality_for_scalars() {
        let pred = Predicate::All(vec![
            Predicate::Term(Field::Group, "deploy-1".into()),
            Predicate::Term(Field::Exact, "hash-abc".into()),
            Predicate::Not(Box::new(Predicate::Term(Field::Tokens, "error".into()))),
            Predicate::Time(
                Comparison::Ge,
                Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap(),
            ),
        ]);
        let mut qb: QueryBuilder<'_, Postgres> = QueryBuilder::new("");
        push_predicate(&mut qb, &pred);
        assert_eq!(
            qb.sql(),
            "(event_group = $1 AND exact @> $2 AND (NOT tokens @> $3) AND occurred_at_ns >= $4)"
        );
    }
}
