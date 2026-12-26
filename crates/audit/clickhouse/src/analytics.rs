use async_trait::async_trait;
use chrono::{DateTime, Utc};

use acteon_audit::analytics::AnalyticsStore;
use acteon_audit::error::AuditError;
use acteon_core::analytics::{
    AnalyticsBucket, AnalyticsInterval, AnalyticsMetric, AnalyticsQuery, AnalyticsResponse,
    AnalyticsTopEntry,
};
use acteon_core::coverage::{CoverageAggregate, CoverageQuery};
use acteon_core::tenant_scope::like_descendants_pattern;

/// Map an `AnalyticsInterval` to the `ClickHouse` time-truncation function.
fn interval_to_ch_func(interval: AnalyticsInterval) -> &'static str {
    match interval {
        AnalyticsInterval::Hourly => "toStartOfHour",
        AnalyticsInterval::Daily => "toStartOfDay",
        AnalyticsInterval::Weekly => "toStartOfWeek",
        AnalyticsInterval::Monthly => "toStartOfMonth",
    }
}

/// Bind value types for parameterized `ClickHouse` queries.
enum BindValue {
    Str(String),
    Millis(i64),
}

/// Build a parameterized WHERE clause from the analytics query.
///
/// Returns `(clause, binds)` where `clause` uses `?` placeholders and `binds`
/// contains the values to bind in order.
fn build_analytics_where(
    query: &AnalyticsQuery,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> (String, Vec<BindValue>) {
    let mut conditions = Vec::new();
    let mut binds = Vec::new();

    let string_filters: &[(&Option<String>, &str)] = &[
        (&query.namespace, "namespace"),
        (&query.tenant, "tenant"),
        (&query.provider, "provider"),
        (&query.action_type, "action_type"),
        (&query.outcome, "outcome"),
    ];

    for (value, col) in string_filters {
        if let Some(v) = value {
            conditions.push(format!("{col} = ?"));
            binds.push(BindValue::Str(v.clone()));
        }
    }

    // Hierarchical tenant authorization scope (server-set). Empty scope is
    // unrestricted; otherwise the record's tenant must be covered by ANY of the
    // caller's granted patterns (exact match OR dot-descendant).
    if !query.tenant_scope.is_empty() {
        let mut scope_terms: Vec<String> = Vec::with_capacity(query.tenant_scope.len());
        for p in &query.tenant_scope {
            scope_terms.push("(tenant = ? OR tenant LIKE ?)".to_string());
            binds.push(BindValue::Str(p.clone()));
            binds.push(BindValue::Str(like_descendants_pattern(p)));
        }
        conditions.push(format!("({})", scope_terms.join(" OR ")));
    }

    // Exclude pre-execution intent records (compliance two-phase): on the
    // audit trail but never counted in analytics.
    conditions.push("outcome <> ?".to_string());
    binds.push(BindValue::Str(acteon_audit::INTENT_OUTCOME.to_owned()));

    // Time range: dispatched_at is stored as milliseconds since epoch.
    conditions.push("dispatched_at >= ?".to_string());
    binds.push(BindValue::Millis(from.timestamp_millis()));
    conditions.push("dispatched_at <= ?".to_string());
    binds.push(BindValue::Millis(to.timestamp_millis()));

    let clause = if conditions.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conditions.join(" AND "))
    };

    (clause, binds)
}

/// Apply bind values to a `ClickHouse` query in order.
fn apply_binds(mut q: clickhouse::query::Query, binds: &[BindValue]) -> clickhouse::query::Query {
    for b in binds {
        match b {
            BindValue::Str(s) => q = q.bind(s.as_str()),
            BindValue::Millis(ms) => q = q.bind(*ms),
        }
    }
    q
}

/// Lightweight analytics store backed by a `ClickHouse` client.
///
/// Created via the `analytics()` method on `ClickHouseAuditStore` — shares the same client.
pub struct ClickHouseAnalyticsStore {
    client: clickhouse::Client,
    table: String,
}

impl ClickHouseAnalyticsStore {
    /// Create a new `ClickHouseAnalyticsStore`.
    pub fn new(client: clickhouse::Client, table: String) -> Self {
        Self { client, table }
    }

    fn client(&self) -> &clickhouse::Client {
        &self.client
    }

    fn table_name(&self) -> &str {
        &self.table
    }
}

/// Row type for bucket aggregation results.
#[derive(clickhouse::Row, serde::Deserialize)]
struct BucketRow {
    /// Bucket timestamp as milliseconds since epoch.
    bucket: i64,
    cnt: u64,
    group_label: String,
    avg_dur: f64,
    p50_dur: f64,
    p95_dur: f64,
    p99_dur: f64,
    failed_cnt: u64,
}

/// Row type for top-N queries.
#[derive(clickhouse::Row, serde::Deserialize)]
struct TopRow {
    label: String,
    cnt: u64,
}

/// Row type for rule coverage aggregation.
///
/// `ClickHouse` does not support `NULL` in plain columns; `matched_rule` is
/// stored as an empty string when no rule matched. We translate empty strings
/// to `None` when emitting [`CoverageAggregate`].
#[derive(clickhouse::Row, serde::Deserialize)]
struct CoverageRow {
    namespace: String,
    tenant: String,
    provider: String,
    action_type: String,
    matched_rule: String,
    cnt: u64,
}

/// Convert raw `ClickHouse` `BucketRow` aggregates into [`AnalyticsBucket`]s
/// and return the summed `total_count`.
#[allow(clippy::cast_precision_loss)]
fn convert_bucket_rows(
    rows: Vec<BucketRow>,
    metric: AnalyticsMetric,
) -> (Vec<AnalyticsBucket>, u64) {
    let mut total_count = 0u64;
    let buckets = rows
        .into_iter()
        .map(|row| {
            total_count += row.cnt;
            let ts = DateTime::from_timestamp_millis(row.bucket).unwrap_or_default();
            let group = if row.group_label.is_empty() {
                None
            } else {
                Some(row.group_label)
            };

            let error_rate = if metric == AnalyticsMetric::ErrorRate {
                if row.cnt > 0 {
                    Some(row.failed_cnt as f64 / row.cnt as f64)
                } else {
                    Some(0.0)
                }
            } else {
                None
            };

            let is_latency = metric == AnalyticsMetric::Latency;
            AnalyticsBucket {
                timestamp: ts,
                count: row.cnt,
                group,
                avg_duration_ms: is_latency.then_some(row.avg_dur),
                p50_duration_ms: is_latency.then_some(row.p50_dur),
                p95_duration_ms: is_latency.then_some(row.p95_dur),
                p99_duration_ms: is_latency.then_some(row.p99_dur),
                error_rate,
            }
        })
        .collect();
    (buckets, total_count)
}

/// Run the Top-N `action_type` aggregation for [`AnalyticsMetric::TopActionTypes`].
#[allow(clippy::cast_precision_loss)]
async fn query_top_action_types(
    client: &clickhouse::Client,
    table: &str,
    where_clause: &str,
    binds: &[BindValue],
    top_n: usize,
    total_count: u64,
) -> Result<Vec<AnalyticsTopEntry>, AuditError> {
    let top_sql = format!(
        "SELECT action_type AS label, count() AS cnt \
         FROM {table} {where_clause} \
         GROUP BY action_type \
         ORDER BY cnt DESC \
         LIMIT {top_n}"
    );

    let tq = apply_binds(client.query(&top_sql), binds);
    let top_rows: Vec<TopRow> = tq
        .fetch_all::<TopRow>()
        .await
        .map_err(|e| AuditError::Storage(e.to_string()))?;

    Ok(top_rows
        .into_iter()
        .map(|row| {
            let pct = if total_count > 0 {
                (row.cnt as f64 / total_count as f64) * 100.0
            } else {
                0.0
            };
            AnalyticsTopEntry {
                label: row.label,
                count: row.cnt,
                percentage: pct,
            }
        })
        .collect())
}

#[async_trait]
impl AnalyticsStore for ClickHouseAnalyticsStore {
    async fn query_analytics(
        &self,
        query: &AnalyticsQuery,
    ) -> Result<AnalyticsResponse, AuditError> {
        let now = Utc::now();
        let from = query
            .from
            .unwrap_or_else(|| now - chrono::Duration::days(7));
        let to = query.to.unwrap_or(now);
        let trunc_fn = interval_to_ch_func(query.interval);
        let top_n = query.top_n.unwrap_or(10).clamp(1, 1000);

        let (where_clause, binds) = build_analytics_where(query, from, to);

        let bucket_expr =
            format!("toUnixTimestamp64Milli({trunc_fn}(fromUnixTimestamp64Milli(dispatched_at)))");

        let group_col = query.group_by.as_deref().and_then(|dim| match dim {
            "provider" | "action_type" | "outcome" | "namespace" | "tenant" => Some(dim),
            _ => None,
        });
        let (group_select, group_by_extra) = if let Some(col) = group_col {
            (format!(", {col} AS group_label"), format!(", {col}"))
        } else {
            (", '' AS group_label".to_string(), String::new())
        };

        let extra_selects = match query.metric {
            AnalyticsMetric::Latency => {
                ", avg(duration_ms) AS avg_dur, \
                 quantile(0.5)(duration_ms) AS p50_dur, \
                 quantile(0.95)(duration_ms) AS p95_dur, \
                 quantile(0.99)(duration_ms) AS p99_dur, \
                 0 AS failed_cnt"
            }
            AnalyticsMetric::ErrorRate => {
                ", 0 AS avg_dur, 0 AS p50_dur, 0 AS p95_dur, 0 AS p99_dur, \
                 countIf(outcome = 'failed') AS failed_cnt"
            }
            _ => ", 0 AS avg_dur, 0 AS p50_dur, 0 AS p95_dur, 0 AS p99_dur, 0 AS failed_cnt",
        };

        let sql = format!(
            "SELECT {bucket_expr} AS bucket, \
             count() AS cnt{group_select}{extra_selects} \
             FROM {table} {where_clause} \
             GROUP BY bucket{group_by_extra} \
             ORDER BY bucket ASC",
            table = self.table_name(),
        );

        let q = apply_binds(self.client().query(&sql), &binds);
        let rows: Vec<BucketRow> = q
            .fetch_all::<BucketRow>()
            .await
            .map_err(|e| AuditError::Storage(e.to_string()))?;

        let (buckets, total_count) = convert_bucket_rows(rows, query.metric);

        let top_entries = if query.metric == AnalyticsMetric::TopActionTypes {
            query_top_action_types(
                self.client(),
                self.table_name(),
                &where_clause,
                &binds,
                top_n,
                total_count,
            )
            .await?
        } else {
            Vec::new()
        };

        Ok(AnalyticsResponse {
            metric: query.metric,
            interval: query.interval,
            from,
            to,
            buckets,
            top_entries,
            total_count,
        })
    }

    async fn rule_coverage(
        &self,
        query: &CoverageQuery,
    ) -> Result<Vec<CoverageAggregate>, AuditError> {
        let now = Utc::now();
        let from = query
            .from
            .unwrap_or_else(|| now - chrono::Duration::days(7));
        let to = query.to.unwrap_or(now);

        let mut conditions: Vec<String> = Vec::new();
        let mut binds: Vec<BindValue> = Vec::new();

        if let Some(ref ns) = query.namespace {
            conditions.push("namespace = ?".to_string());
            binds.push(BindValue::Str(ns.clone()));
        }
        if let Some(ref t) = query.tenant {
            conditions.push("tenant = ?".to_string());
            binds.push(BindValue::Str(t.clone()));
        }

        // Hierarchical tenant authorization scope (server-set). Empty scope is
        // unrestricted; otherwise the record's tenant must be covered by ANY of
        // the caller's granted patterns (exact match OR dot-descendant).
        if !query.tenant_scope.is_empty() {
            let mut scope_terms: Vec<String> = Vec::with_capacity(query.tenant_scope.len());
            for p in &query.tenant_scope {
                scope_terms.push("(tenant = ? OR tenant LIKE ?)".to_string());
                binds.push(BindValue::Str(p.clone()));
                binds.push(BindValue::Str(like_descendants_pattern(p)));
            }
            conditions.push(format!("({})", scope_terms.join(" OR ")));
        }

        // Exclude pre-execution intent records from coverage counts.
        conditions.push("outcome <> ?".to_string());
        binds.push(BindValue::Str(acteon_audit::INTENT_OUTCOME.to_owned()));

        conditions.push("dispatched_at >= ?".to_string());
        binds.push(BindValue::Millis(from.timestamp_millis()));
        conditions.push("dispatched_at <= ?".to_string());
        binds.push(BindValue::Millis(to.timestamp_millis()));

        let where_clause = format!("WHERE {}", conditions.join(" AND "));

        let sql = format!(
            "SELECT namespace, tenant, provider, action_type, matched_rule, count() AS cnt \
             FROM {table} {where_clause} \
             GROUP BY namespace, tenant, provider, action_type, matched_rule \
             ORDER BY namespace, tenant, provider, action_type, matched_rule",
            table = self.table_name(),
        );

        let q = apply_binds(self.client().query(&sql), &binds);
        let rows: Vec<CoverageRow> = q
            .fetch_all::<CoverageRow>()
            .await
            .map_err(|e| AuditError::Storage(e.to_string()))?;

        Ok(rows
            .into_iter()
            .map(|row| CoverageAggregate {
                namespace: row.namespace,
                tenant: row.tenant,
                provider: row.provider,
                action_type: row.action_type,
                matched_rule: if row.matched_rule.is_empty() {
                    None
                } else {
                    Some(row.matched_rule)
                },
                count: row.cnt,
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};

    use super::{AnalyticsQuery, BindValue, build_analytics_where};
    use acteon_core::analytics::{AnalyticsInterval, AnalyticsMetric};

    /// `AnalyticsQuery` has no `Default`; build a minimal base with no filters.
    fn base_query() -> AnalyticsQuery {
        AnalyticsQuery {
            metric: AnalyticsMetric::Volume,
            namespace: None,
            tenant: None,
            provider: None,
            action_type: None,
            outcome: None,
            interval: AnalyticsInterval::Daily,
            from: None,
            to: None,
            group_by: None,
            top_n: None,
            tenant_scope: Vec::new(),
        }
    }

    /// Render a bind list as comparable strings: `Str` verbatim, `Millis`
    /// prefixed so the two variants can never collide.
    fn binds_repr(binds: &[BindValue]) -> Vec<String> {
        binds
            .iter()
            .map(|b| match b {
                BindValue::Str(s) => format!("s:{s}"),
                BindValue::Millis(ms) => format!("m:{ms}"),
            })
            .collect()
    }

    #[test]
    fn build_analytics_where_empty_scope_adds_no_scope_predicate() {
        // An empty scope must be byte-for-byte identical to a no-scope query:
        // only the time-range conditions remain.
        let from = Utc.timestamp_opt(1_000, 0).unwrap();
        let to = Utc.timestamp_opt(2_000, 0).unwrap();
        let (clause, binds) = build_analytics_where(&base_query(), from, to);
        assert_eq!(
            clause,
            "WHERE outcome <> ? AND dispatched_at >= ? AND dispatched_at <= ?"
        );
        assert_eq!(
            binds_repr(&binds),
            vec![
                "s:pending".to_owned(),
                format!("m:{}", from.timestamp_millis()),
                format!("m:{}", to.timestamp_millis()),
            ]
        );
    }

    #[test]
    fn build_analytics_where_single_scope_pattern() {
        let from = Utc.timestamp_opt(1_000, 0).unwrap();
        let to = Utc.timestamp_opt(2_000, 0).unwrap();
        let (clause, binds) = build_analytics_where(
            &AnalyticsQuery {
                tenant_scope: vec!["acme".to_owned()],
                ..base_query()
            },
            from,
            to,
        );
        assert_eq!(
            clause,
            "WHERE ((tenant = ? OR tenant LIKE ?)) \
             AND outcome <> ? AND dispatched_at >= ? AND dispatched_at <= ?"
        );
        assert_eq!(
            binds_repr(&binds),
            vec![
                "s:acme".to_owned(),
                "s:acme.%".to_owned(),
                "s:pending".to_owned(),
                format!("m:{}", from.timestamp_millis()),
                format!("m:{}", to.timestamp_millis()),
            ]
        );
    }

    #[test]
    fn build_analytics_where_multi_scope_or_group() {
        let from = Utc.timestamp_opt(1_000, 0).unwrap();
        let to = Utc.timestamp_opt(2_000, 0).unwrap();
        let (clause, binds) = build_analytics_where(
            &AnalyticsQuery {
                tenant_scope: vec!["acme".to_owned(), "ac_me".to_owned()],
                ..base_query()
            },
            from,
            to,
        );
        assert_eq!(
            clause,
            "WHERE ((tenant = ? OR tenant LIKE ?) OR (tenant = ? OR tenant LIKE ?)) \
             AND outcome <> ? AND dispatched_at >= ? AND dispatched_at <= ?"
        );
        // Note the LIKE-escape of `_` in the second pattern.
        assert_eq!(
            binds_repr(&binds),
            vec![
                "s:acme".to_owned(),
                "s:acme.%".to_owned(),
                "s:ac_me".to_owned(),
                "s:ac\\_me.%".to_owned(),
                "s:pending".to_owned(),
                format!("m:{}", from.timestamp_millis()),
                format!("m:{}", to.timestamp_millis()),
            ]
        );
    }

    #[test]
    fn build_analytics_where_scope_anded_with_exact_tenant() {
        let from = Utc.timestamp_opt(1_000, 0).unwrap();
        let to = Utc.timestamp_opt(2_000, 0).unwrap();
        let (clause, binds) = build_analytics_where(
            &AnalyticsQuery {
                tenant: Some("acme".to_owned()),
                tenant_scope: vec!["acme".to_owned()],
                ..base_query()
            },
            from,
            to,
        );
        assert_eq!(
            clause,
            "WHERE tenant = ? AND ((tenant = ? OR tenant LIKE ?)) \
             AND outcome <> ? AND dispatched_at >= ? AND dispatched_at <= ?"
        );
        assert_eq!(
            binds_repr(&binds),
            vec![
                "s:acme".to_owned(),
                "s:acme".to_owned(),
                "s:acme.%".to_owned(),
                "s:pending".to_owned(),
                format!("m:{}", from.timestamp_millis()),
                format!("m:{}", to.timestamp_millis()),
            ]
        );
    }
}
