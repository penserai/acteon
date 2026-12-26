use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use acteon_audit::analytics::AnalyticsStore;
use acteon_audit::cursor::{AuditCursor, CursorKind};
use acteon_audit::error::AuditError;
use acteon_audit::record::{AuditPage, AuditQuery, AuditRecord};
use acteon_audit::store::AuditStore;
use acteon_core::tenant_scope::like_descendants_pattern;

use crate::analytics::ClickHouseAnalyticsStore;
use crate::config::ClickHouseAuditConfig;
use crate::migrations;

// ---------------------------------------------------------------------------
// Row types for ClickHouse serde
// ---------------------------------------------------------------------------

/// Row layout used when inserting audit records into `ClickHouse`.
#[derive(clickhouse::Row, serde::Serialize)]
struct AuditInsertRow {
    id: String,
    action_id: String,
    chain_id: Option<String>,
    namespace: String,
    tenant: String,
    provider: String,
    action_type: String,
    verdict: String,
    matched_rule: Option<String>,
    outcome: String,
    /// JSON-serialised `serde_json::Value`.
    action_payload: Option<String>,
    /// JSON-serialised `serde_json::Value`.
    verdict_details: String,
    /// JSON-serialised `serde_json::Value`.
    outcome_details: String,
    /// JSON-serialised `serde_json::Value`.
    metadata: String,
    /// Milliseconds since the Unix epoch.
    dispatched_at: i64,
    /// Milliseconds since the Unix epoch.
    completed_at: i64,
    duration_ms: u64,
    /// Milliseconds since the Unix epoch, if set.
    expires_at: Option<i64>,
    caller_id: String,
    auth_method: String,
    record_hash: Option<String>,
    previous_hash: Option<String>,
    sequence_number: Option<u64>,
    /// JSON-serialised `Vec<serde_json::Value>`.
    attachment_metadata: String,
    signature: Option<String>,
    signer_id: Option<String>,
    kid: Option<String>,
    canonical_hash: Option<String>,
}

/// Row layout used when reading audit records from `ClickHouse`.
#[derive(clickhouse::Row, serde::Deserialize)]
struct AuditSelectRow {
    id: String,
    action_id: String,
    chain_id: Option<String>,
    namespace: String,
    tenant: String,
    provider: String,
    action_type: String,
    verdict: String,
    matched_rule: Option<String>,
    outcome: String,
    action_payload: Option<String>,
    verdict_details: String,
    outcome_details: String,
    metadata: String,
    dispatched_at: i64,
    completed_at: i64,
    duration_ms: u64,
    expires_at: Option<i64>,
    caller_id: String,
    auth_method: String,
    record_hash: Option<String>,
    previous_hash: Option<String>,
    sequence_number: Option<u64>,
    attachment_metadata: String,
    signature: Option<String>,
    signer_id: Option<String>,
    kid: Option<String>,
    canonical_hash: Option<String>,
}

// ---------------------------------------------------------------------------
// Conversions
// ---------------------------------------------------------------------------

impl From<AuditRecord> for AuditInsertRow {
    fn from(r: AuditRecord) -> Self {
        Self {
            id: r.id,
            action_id: r.action_id,
            chain_id: r.chain_id,
            namespace: r.namespace,
            tenant: r.tenant,
            provider: r.provider,
            action_type: r.action_type,
            verdict: r.verdict,
            matched_rule: r.matched_rule,
            outcome: r.outcome,
            action_payload: r
                .action_payload
                .map(|v| serde_json::to_string(&v).unwrap_or_default()),
            verdict_details: serde_json::to_string(&r.verdict_details).unwrap_or_default(),
            outcome_details: serde_json::to_string(&r.outcome_details).unwrap_or_default(),
            metadata: serde_json::to_string(&r.metadata).unwrap_or_default(),
            dispatched_at: r.dispatched_at.timestamp_millis(),
            completed_at: r.completed_at.timestamp_millis(),
            duration_ms: r.duration_ms,
            expires_at: r.expires_at.map(|dt| dt.timestamp_millis()),
            caller_id: r.caller_id,
            auth_method: r.auth_method,
            record_hash: r.record_hash,
            previous_hash: r.previous_hash,
            sequence_number: r.sequence_number,
            attachment_metadata: serde_json::to_string(&r.attachment_metadata)
                .unwrap_or_else(|_| "[]".to_owned()),
            signature: r.signature,
            signer_id: r.signer_id,
            kid: r.kid,
            canonical_hash: r.canonical_hash,
        }
    }
}

impl From<AuditSelectRow> for AuditRecord {
    fn from(row: AuditSelectRow) -> Self {
        Self {
            id: row.id,
            action_id: row.action_id,
            chain_id: row.chain_id,
            namespace: row.namespace,
            tenant: row.tenant,
            provider: row.provider,
            action_type: row.action_type,
            verdict: row.verdict,
            matched_rule: row.matched_rule,
            outcome: row.outcome,
            action_payload: row
                .action_payload
                .and_then(|s| serde_json::from_str(&s).ok()),
            verdict_details: serde_json::from_str(&row.verdict_details)
                .unwrap_or(serde_json::Value::Null),
            outcome_details: serde_json::from_str(&row.outcome_details)
                .unwrap_or(serde_json::Value::Null),
            metadata: serde_json::from_str(&row.metadata).unwrap_or(serde_json::Value::Null),
            dispatched_at: millis_to_datetime(row.dispatched_at),
            completed_at: millis_to_datetime(row.completed_at),
            duration_ms: row.duration_ms,
            expires_at: row.expires_at.map(millis_to_datetime),
            caller_id: row.caller_id,
            auth_method: row.auth_method,
            record_hash: row.record_hash,
            previous_hash: row.previous_hash,
            sequence_number: row.sequence_number,
            attachment_metadata: serde_json::from_str(&row.attachment_metadata).unwrap_or_default(),
            signature: row.signature,
            signer_id: row.signer_id,
            kid: row.kid,
            canonical_hash: row.canonical_hash,
        }
    }
}

/// Convert milliseconds since the Unix epoch to a `DateTime<Utc>`.
fn millis_to_datetime(ms: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(ms).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// SQL helpers
// ---------------------------------------------------------------------------

/// The explicit column list used in SELECT statements so that column ordering
/// is deterministic and matches the `AuditSelectRow` field order.
const SELECT_COLUMNS: &str = "\
    id, action_id, chain_id, namespace, tenant, provider, action_type, verdict, \
    matched_rule, outcome, action_payload, verdict_details, outcome_details, \
    metadata, dispatched_at, completed_at, duration_ms, expires_at, \
    caller_id, auth_method, record_hash, previous_hash, sequence_number, \
    attachment_metadata, signature, signer_id, kid, canonical_hash";

/// Build a `WHERE` clause and its corresponding SQL fragment from an
/// [`AuditQuery`]. Returns the SQL string with placeholders and a vector of
/// values to bind.
fn build_where_clause(query: &AuditQuery) -> (String, Vec<String>) {
    let mut conditions: Vec<String> = Vec::new();
    let mut binds: Vec<String> = Vec::new();

    let string_filters: &[(&Option<String>, &str)] = &[
        (&query.namespace, "namespace"),
        (&query.tenant, "tenant"),
        (&query.provider, "provider"),
        (&query.action_type, "action_type"),
        (&query.outcome, "outcome"),
        (&query.verdict, "verdict"),
        (&query.matched_rule, "matched_rule"),
        (&query.caller_id, "caller_id"),
        (&query.chain_id, "chain_id"),
        (&query.signer_id, "signer_id"),
        (&query.kid, "kid"),
    ];

    for (value, col) in string_filters {
        if let Some(v) = value {
            conditions.push(format!("{col} = ?"));
            binds.push(v.clone());
        }
    }

    // Hierarchical tenant authorization scope (server-set). Empty scope is
    // unrestricted; otherwise the record's tenant must be covered by ANY of the
    // caller's granted patterns (exact match OR dot-descendant).
    if !query.tenant_scope.is_empty() {
        let mut scope_terms: Vec<String> = Vec::with_capacity(query.tenant_scope.len());
        for p in &query.tenant_scope {
            scope_terms.push("(tenant = ? OR tenant LIKE ?)".to_string());
            binds.push(p.clone());
            binds.push(like_descendants_pattern(p));
        }
        conditions.push(format!("({})", scope_terms.join(" OR ")));
    }

    if let Some(from) = query.from {
        conditions.push(format!("dispatched_at >= {}", from.timestamp_millis()));
    }

    if let Some(to) = query.to {
        conditions.push(format!("dispatched_at <= {}", to.timestamp_millis()));
    }

    if conditions.is_empty() {
        (String::new(), binds)
    } else {
        (format!("WHERE {}", conditions.join(" AND ")), binds)
    }
}

// ---------------------------------------------------------------------------
// Store
// ---------------------------------------------------------------------------

/// `ClickHouse`-backed audit store.
///
/// Stores audit records in a `MergeTree` table ordered by
/// `(namespace, tenant, dispatched_at)`.  JSON fields are serialised to
/// `String` columns because `ClickHouse`'s native JSON type is experimental.
///
/// # Cleanup behaviour
///
/// [`cleanup_expired`](AuditStore::cleanup_expired) issues an `ALTER TABLE
/// ... DELETE` mutation.  `ClickHouse` mutations are asynchronous, so the
/// returned count is an *estimate* obtained by counting matching rows
/// immediately before the mutation is submitted.
pub struct ClickHouseAuditStore {
    client: clickhouse::Client,
    table: String,
}

fn validate_sql_prefix(prefix: &str) -> Result<(), AuditError> {
    if prefix.is_empty() {
        return Ok(());
    }
    let valid = prefix.len() <= 63
        && prefix
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && prefix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if !valid {
        return Err(AuditError::Storage(format!(
            "invalid ClickHouse audit table prefix '{prefix}': expected [A-Za-z_][A-Za-z0-9_]*"
        )));
    }
    Ok(())
}

impl ClickHouseAuditStore {
    /// Create a new store, connecting to `ClickHouse` and running migrations.
    pub async fn new(config: &ClickHouseAuditConfig) -> Result<Self, AuditError> {
        validate_sql_prefix(&config.prefix)?;
        let client = clickhouse::Client::default()
            .with_url(&config.url)
            .with_database(&config.database);

        migrations::run_migrations(&client, &config.prefix)
            .await
            .map_err(|e| AuditError::Storage(e.to_string()))?;

        Ok(Self {
            client,
            table: format!("{}audit", config.prefix),
        })
    }

    /// Access the `ClickHouse` client.
    pub fn client(&self) -> &clickhouse::Client {
        &self.client
    }

    /// Access the table name.
    pub fn table_name(&self) -> &str {
        &self.table
    }

    /// Create from an existing `clickhouse::Client` (useful for testing).
    pub async fn from_client(client: clickhouse::Client, prefix: &str) -> Result<Self, AuditError> {
        validate_sql_prefix(prefix)?;
        migrations::run_migrations(&client, prefix)
            .await
            .map_err(|e| AuditError::Storage(e.to_string()))?;

        Ok(Self {
            client,
            table: format!("{prefix}audit"),
        })
    }
}

#[async_trait]
impl AuditStore for ClickHouseAuditStore {
    async fn record(&self, entry: AuditRecord) -> Result<(), AuditError> {
        let row = AuditInsertRow::from(entry);

        let mut insert = self
            .client
            .insert::<AuditInsertRow>(&self.table)
            .await
            .map_err(|e| AuditError::Storage(e.to_string()))?;

        insert
            .write(&row)
            .await
            .map_err(|e| AuditError::Storage(e.to_string()))?;

        insert
            .end()
            .await
            .map_err(|e| AuditError::Storage(e.to_string()))?;

        Ok(())
    }

    async fn get_by_id(&self, id: &str) -> Result<Option<AuditRecord>, AuditError> {
        let sql = format!("SELECT {SELECT_COLUMNS} FROM {} WHERE id = ?", self.table);

        let rows = self
            .client
            .query(&sql)
            .bind(id)
            .fetch_all::<AuditSelectRow>()
            .await
            .map_err(|e| AuditError::Storage(e.to_string()))?;

        Ok(rows.into_iter().next().map(Into::into))
    }

    async fn get_by_action_id(&self, action_id: &str) -> Result<Option<AuditRecord>, AuditError> {
        let sql = format!(
            "SELECT {SELECT_COLUMNS} FROM {} WHERE action_id = ? ORDER BY dispatched_at DESC LIMIT 1",
            self.table,
        );

        let rows = self
            .client
            .query(&sql)
            .bind(action_id)
            .fetch_all::<AuditSelectRow>()
            .await
            .map_err(|e| AuditError::Storage(e.to_string()))?;

        Ok(rows.into_iter().next().map(Into::into))
    }

    async fn query(&self, query: &AuditQuery) -> Result<AuditPage, AuditError> {
        let limit = query.effective_limit();
        let (mut where_clause, binds) = build_where_clause(query);

        let cursor = query
            .cursor
            .as_deref()
            .map(AuditCursor::decode)
            .transpose()?;

        if let Some(ref cursor) = cursor {
            append_clickhouse_cursor_predicate(
                &mut where_clause,
                cursor,
                query.sort_by_sequence_asc,
            )?;
        }

        // Count query — only on the offset path. Cursor pagination skips
        // the count for O(limit) page latency.
        let total = if cursor.is_none() {
            let count_sql = format!("SELECT count() FROM {} {where_clause}", self.table);
            let mut q = self.client.query(&count_sql);
            for b in &binds {
                q = q.bind(b);
            }
            let count = q
                .fetch_one::<u64>()
                .await
                .map_err(|e| AuditError::Storage(e.to_string()))?;
            Some(count)
        } else {
            None
        };

        // Data query.
        let order_clause = if query.sort_by_sequence_asc {
            "ORDER BY sequence_number ASC, id ASC"
        } else if query.sort_by_sequence_desc {
            // Hash-chain tip selection: greatest sequence number first.
            "ORDER BY sequence_number DESC, id DESC"
        } else {
            "ORDER BY dispatched_at DESC, id DESC"
        };
        let offset = if cursor.is_some() {
            0
        } else {
            query.effective_offset()
        };
        // Fetch limit + 1 to detect whether another page exists.
        let probe = limit + 1;
        let data_sql = format!(
            "SELECT {SELECT_COLUMNS} FROM {} {where_clause} {order_clause} LIMIT {probe} OFFSET {offset}",
            self.table,
        );

        let mut data_q = self.client.query(&data_sql);
        for b in &binds {
            data_q = data_q.bind(b);
        }
        if let Some(ref cursor) = cursor
            && let CursorKind::Ts = cursor.kind
        {
            data_q = data_q.bind(cursor.id.as_deref().unwrap_or(""));
        }

        let rows = data_q
            .fetch_all::<AuditSelectRow>()
            .await
            .map_err(|e| AuditError::Storage(e.to_string()))?;

        let mut records: Vec<AuditRecord> = rows.into_iter().map(Into::into).collect();
        let has_more = records.len() > limit as usize;
        if has_more {
            records.truncate(limit as usize);
        }

        let next_cursor = if has_more {
            encode_clickhouse_next_cursor(&records, query.sort_by_sequence_asc)?
        } else {
            None
        };

        Ok(AuditPage {
            records,
            total,
            limit,
            offset,
            next_cursor,
        })
    }

    /// Remove expired audit records.
    ///
    /// `ClickHouse` mutations (`ALTER TABLE ... DELETE`) are asynchronous, so the
    /// returned count is only an *estimate* -- it reflects the number of
    /// matching rows at the instant immediately before the mutation is issued.
    async fn cleanup_expired(&self) -> Result<u64, AuditError> {
        // Count the rows that will be affected so we can return an estimate.
        let count_sql = format!(
            "SELECT count() FROM {} WHERE expires_at IS NOT NULL AND expires_at <= now64(3)",
            self.table,
        );

        let count = self
            .client
            .query(&count_sql)
            .fetch_one::<u64>()
            .await
            .map_err(|e| AuditError::Storage(e.to_string()))?;

        if count > 0 {
            let delete_sql = format!(
                "ALTER TABLE {} DELETE WHERE expires_at IS NOT NULL AND expires_at <= now64(3)",
                self.table,
            );

            self.client
                .query(&delete_sql)
                .execute()
                .await
                .map_err(|e| AuditError::Storage(e.to_string()))?;
        }

        Ok(count)
    }

    fn analytics(&self) -> Option<Arc<dyn AnalyticsStore>> {
        Some(Arc::new(ClickHouseAnalyticsStore::new(
            self.client.clone(),
            self.table.clone(),
        )))
    }
}

fn append_clickhouse_cursor_predicate(
    where_clause: &mut String,
    cursor: &AuditCursor,
    sort_by_sequence_asc: bool,
) -> Result<(), AuditError> {
    let prefix = if where_clause.is_empty() {
        "WHERE"
    } else {
        "AND"
    };
    match cursor.kind {
        CursorKind::Ts => {
            if sort_by_sequence_asc {
                return Err(AuditError::Serialization(
                    "cursor kind 'ts' does not match sort_by_sequence_asc=true".into(),
                ));
            }
            let ts = cursor.dispatched_at_ms.unwrap_or(0);
            // For the cursor we still interpolate the numeric TS
            // but bind the ID.
            *where_clause = format!("{where_clause} {prefix} (dispatched_at, id) < ({ts}, ?)");
        }
        CursorKind::Seq => {
            if !sort_by_sequence_asc {
                return Err(AuditError::Serialization(
                    "cursor kind 'seq' requires sort_by_sequence_asc=true".into(),
                ));
            }
            let seq = cursor.sequence_number.unwrap_or(0);
            *where_clause = format!("{where_clause} {prefix} sequence_number > {seq}");
        }
    }
    Ok(())
}

fn encode_clickhouse_next_cursor(
    records: &[AuditRecord],
    sort_by_sequence_asc: bool,
) -> Result<Option<String>, AuditError> {
    records
        .last()
        .map(|rec| {
            if sort_by_sequence_asc {
                AuditCursor::from_sequence(rec.sequence_number.unwrap_or(0), rec.id.clone())
            } else {
                AuditCursor::from_timestamp(rec.dispatched_at.timestamp_millis(), rec.id.clone())
            }
        })
        .map(|c| c.encode())
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::{AuditQuery, build_where_clause};

    #[test]
    fn build_where_clause_no_filters_is_empty() {
        let (clause, binds) = build_where_clause(&AuditQuery::default());
        assert!(clause.is_empty());
        assert!(binds.is_empty());
    }

    #[test]
    fn build_where_clause_empty_scope_adds_nothing() {
        // A query with no tenant_scope must be byte-for-byte identical to a
        // no-filter query (preserves today's behavior exactly).
        let baseline = build_where_clause(&AuditQuery::default());
        let scoped = build_where_clause(&AuditQuery {
            tenant_scope: Vec::new(),
            ..Default::default()
        });
        assert_eq!(baseline, scoped);
    }

    #[test]
    fn build_where_clause_single_scope_pattern() {
        let (clause, binds) = build_where_clause(&AuditQuery {
            tenant_scope: vec!["acme".to_owned()],
            ..Default::default()
        });
        assert_eq!(clause, "WHERE ((tenant = ? OR tenant LIKE ?))");
        assert_eq!(binds, vec!["acme".to_owned(), "acme.%".to_owned()]);
    }

    #[test]
    fn build_where_clause_multi_scope_or_group() {
        let (clause, binds) = build_where_clause(&AuditQuery {
            tenant_scope: vec!["acme".to_owned(), "globex".to_owned()],
            ..Default::default()
        });
        assert_eq!(
            clause,
            "WHERE ((tenant = ? OR tenant LIKE ?) OR (tenant = ? OR tenant LIKE ?))"
        );
        assert_eq!(
            binds,
            vec![
                "acme".to_owned(),
                "acme.%".to_owned(),
                "globex".to_owned(),
                "globex.%".to_owned(),
            ]
        );
    }

    #[test]
    fn build_where_clause_scope_anded_with_exact_tenant() {
        // The scope group is ANDed with the existing exact tenant filter; binds
        // appear in SQL order (exact tenant first, then the scope pair).
        let (clause, binds) = build_where_clause(&AuditQuery {
            tenant: Some("acme".to_owned()),
            tenant_scope: vec!["acme".to_owned()],
            ..Default::default()
        });
        assert_eq!(
            clause,
            "WHERE tenant = ? AND ((tenant = ? OR tenant LIKE ?))"
        );
        assert_eq!(
            binds,
            vec!["acme".to_owned(), "acme".to_owned(), "acme.%".to_owned()]
        );
    }

    #[test]
    fn build_where_clause_scope_escapes_like_metachars() {
        let (_clause, binds) = build_where_clause(&AuditQuery {
            tenant_scope: vec!["ac_me".to_owned()],
            ..Default::default()
        });
        assert_eq!(binds, vec!["ac_me".to_owned(), "ac\\_me.%".to_owned()]);
    }
}
