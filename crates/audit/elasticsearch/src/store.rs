use async_trait::async_trait;
use chrono::Utc;

use acteon_audit::cursor::{AuditCursor, CursorKind};
use acteon_audit::error::AuditError;
use acteon_audit::record::{AuditPage, AuditQuery, AuditRecord};
use acteon_audit::store::AuditStore;

use crate::config::ElasticsearchAuditConfig;

/// Elasticsearch-backed audit store using the REST API via `reqwest`.
///
/// Documents are indexed into a single Elasticsearch index whose name is
/// derived from [`ElasticsearchAuditConfig::index_name`]. The index mapping
/// is created automatically on construction if it does not already exist.
pub struct ElasticsearchAuditStore {
    client: reqwest::Client,
    base_url: String,
    index: String,
    username: Option<String>,
    password: Option<String>,
}

/// Percent-encode a single Elasticsearch URL path segment (RFC 3986
/// unreserved characters pass through; everything else including `/`, `?`,
/// `#`, and `%` is encoded) so untrusted document IDs cannot traverse paths.
fn encode_es_path_segment(segment: &str) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(segment.len());
    for byte in segment.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(*byte as char);
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

fn validate_index_prefix(prefix: &str) -> Result<(), AuditError> {
    if prefix.is_empty()
        || prefix.len() > 128
        || !prefix
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
    {
        return Err(AuditError::Storage(format!(
            "invalid Elasticsearch index_prefix '{prefix}': expected 1..=128 chars from [a-z0-9_-]"
        )));
    }
    Ok(())
}

impl ElasticsearchAuditStore {
    /// Create a new store, optionally configured with basic authentication.
    ///
    /// This constructor builds the HTTP client, resolves the index name from
    /// the provided configuration, and ensures the index exists with the
    /// correct mapping.
    pub async fn new(config: &ElasticsearchAuditConfig) -> Result<Self, AuditError> {
        let client = reqwest::Client::builder()
            .use_rustls_tls()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .map_err(|e| AuditError::Storage(e.to_string()))?;

        Self::from_client(config, client).await
    }

    /// Create a new store with a custom `reqwest::Client`.
    ///
    /// Useful for sharing a TLS-configured client across components.
    pub async fn from_client(
        config: &ElasticsearchAuditConfig,
        client: reqwest::Client,
    ) -> Result<Self, AuditError> {
        validate_index_prefix(&config.index_prefix)?;
        let base_url = config.url.trim_end_matches('/').to_owned();
        let index = config.index_name();

        let store = Self {
            client,
            base_url,
            index,
            username: config.username.clone(),
            password: config.password.clone(),
        };

        store.ensure_index().await?;
        Ok(store)
    }

    /// Build a [`reqwest::RequestBuilder`] for the given method and path,
    /// applying basic authentication when credentials are configured.
    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let url = format!("{}/{path}", self.base_url);
        let mut req = self.client.request(method, &url);
        if let Some(ref user) = self.username {
            req = req.basic_auth(user, self.password.as_deref());
        }
        req
    }

    /// Create the Elasticsearch index with the expected mapping if it does not
    /// already exist.
    ///
    /// A `400 Bad Request` response containing
    /// `resource_already_exists_exception` is treated as success.
    async fn ensure_index(&self) -> Result<(), AuditError> {
        let mapping = serde_json::json!({
            "mappings": {
                "properties": {
                    "id":               { "type": "keyword" },
                    "action_id":        { "type": "keyword" },
                    "chain_id":         { "type": "keyword" },
                    "namespace":        { "type": "keyword" },
                    "tenant":           { "type": "keyword" },
                    "provider":         { "type": "keyword" },
                    "action_type":      { "type": "keyword" },
                    "verdict":          { "type": "keyword" },
                    "matched_rule":     { "type": "keyword" },
                    "outcome":          { "type": "keyword" },
                    "action_payload":   { "type": "object", "enabled": false },
                    "verdict_details":  { "type": "object", "enabled": false },
                    "outcome_details":  { "type": "object", "enabled": false },
                    "metadata":         { "type": "object", "enabled": false },
                    "dispatched_at":    { "type": "date" },
                    "completed_at":     { "type": "date" },
                    "duration_ms":      { "type": "long" },
                    "expires_at":       { "type": "date" },
                    "caller_id":        { "type": "keyword" },
                    "auth_method":      { "type": "keyword" },
                    "record_hash":      { "type": "keyword" },
                    "previous_hash":    { "type": "keyword" },
                    "sequence_number":  { "type": "long" },
                    "signature":        { "type": "keyword", "index": false },
                    "signer_id":        { "type": "keyword" },
                    "kid":              { "type": "keyword" },
                    "canonical_hash":   { "type": "keyword", "index": false }
                }
            }
        });

        let resp = self
            .request(reqwest::Method::PUT, &self.index)
            .json(&mapping)
            .send()
            .await
            .map_err(|e| AuditError::Storage(e.to_string()))?;

        // 200/201 = created, 400 with "resource_already_exists_exception" = OK
        if resp.status().is_success() || resp.status() == reqwest::StatusCode::BAD_REQUEST {
            tracing::debug!(index = %self.index, "elasticsearch index ensured");
            Ok(())
        } else {
            let body = resp.text().await.unwrap_or_default();
            Err(AuditError::Storage(format!(
                "failed to create index '{}': {body}",
                self.index
            )))
        }
    }
}

// ---------------------------------------------------------------------------
// Elasticsearch response types (internal)
// ---------------------------------------------------------------------------

#[derive(serde::Deserialize)]
struct GetResponse {
    #[serde(rename = "_source")]
    source: AuditRecord,
    found: bool,
}

#[derive(serde::Deserialize)]
struct SearchResponse {
    hits: SearchHits,
}

#[derive(serde::Deserialize)]
struct SearchHits {
    #[serde(default)]
    total: Option<HitsTotal>,
    hits: Vec<SearchHit>,
}

#[derive(serde::Deserialize, Default)]
struct HitsTotal {
    value: u64,
}

#[derive(serde::Deserialize)]
struct SearchHit {
    #[serde(rename = "_source")]
    source: AuditRecord,
    /// Sort values for this hit, used to seed `search_after` for the
    /// next page. Always present when the request specified a `sort`.
    #[serde(default)]
    sort: Vec<serde_json::Value>,
}

#[derive(serde::Deserialize)]
struct DeleteByQueryResponse {
    deleted: u64,
}

// ---------------------------------------------------------------------------
// AuditStore implementation
// ---------------------------------------------------------------------------

/// Build the Elasticsearch `_search` request body and effective offset for an
/// [`AuditQuery`], applying either keyset (`search_after`) or offset pagination.
fn build_es_search_body(
    query: &AuditQuery,
    cursor: Option<&AuditCursor>,
    limit: u32,
) -> Result<(serde_json::Value, u32), AuditError> {
    let es_query = build_es_query(query);
    let sort_clause = if query.sort_by_sequence_asc {
        serde_json::json!([
            { "sequence_number": { "order": "asc", "missing": "_last" } },
            { "id": { "order": "asc" } }
        ])
    } else if query.sort_by_sequence_desc {
        serde_json::json!([
            { "sequence_number": { "order": "desc", "missing": "_last" } },
            { "id": { "order": "desc" } }
        ])
    } else {
        serde_json::json!([
            { "dispatched_at": "desc" },
            { "id": "desc" }
        ])
    };

    // Fetch limit + 1 so we can detect whether another page exists.
    let mut body = serde_json::json!({
        "query": es_query,
        "sort": sort_clause,
        "size": limit + 1,
    });

    let offset = if let Some(cursor) = cursor {
        let search_after = match cursor.kind {
            CursorKind::Ts => {
                if query.sort_by_sequence_asc {
                    return Err(AuditError::Serialization(
                        "cursor kind 'ts' does not match sort_by_sequence_asc=true".into(),
                    ));
                }
                serde_json::json!([
                    cursor.dispatched_at_ms.unwrap_or(0),
                    cursor.id.clone().unwrap_or_default(),
                ])
            }
            CursorKind::Seq => {
                if !query.sort_by_sequence_asc {
                    return Err(AuditError::Serialization(
                        "cursor kind 'seq' requires sort_by_sequence_asc=true".into(),
                    ));
                }
                serde_json::json!([
                    cursor.sequence_number.unwrap_or(0),
                    cursor.id.clone().unwrap_or_default(),
                ])
            }
        };
        body["search_after"] = search_after;
        0
    } else {
        body["from"] = serde_json::json!(query.effective_offset());
        body["track_total_hits"] = serde_json::json!(true);
        query.effective_offset()
    };

    Ok((body, offset))
}

/// Encode the next-page cursor from the last Elasticsearch hit's sort values.
fn encode_es_next_cursor(
    last_sort: Option<Vec<serde_json::Value>>,
    sort_by_sequence_asc: bool,
) -> Option<String> {
    last_sort.and_then(|sort_vals| {
        let id = sort_vals
            .get(1)
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_owned();
        let cursor = if sort_by_sequence_asc {
            let seq = sort_vals
                .first()
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            AuditCursor::from_sequence(seq, id)
        } else {
            let ts = sort_vals
                .first()
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(0);
            AuditCursor::from_timestamp(ts, id)
        };
        cursor.encode().ok()
    })
}

#[async_trait]
impl AuditStore for ElasticsearchAuditStore {
    async fn record(&self, entry: AuditRecord) -> Result<(), AuditError> {
        let encoded_id = encode_es_path_segment(&entry.id);
        let path = format!("{}/_doc/{encoded_id}", self.index);

        let resp = self
            .request(reqwest::Method::PUT, &path)
            .json(&entry)
            .send()
            .await
            .map_err(|e| AuditError::Storage(e.to_string()))?;

        if resp.status().is_success() {
            tracing::debug!(id = %entry.id, "audit record indexed");
            Ok(())
        } else {
            let body = resp.text().await.unwrap_or_default();
            Err(AuditError::Storage(format!(
                "failed to index audit record: {body}"
            )))
        }
    }

    async fn get_by_action_id(&self, action_id: &str) -> Result<Option<AuditRecord>, AuditError> {
        let path = format!("{}/_search", self.index);

        let body = serde_json::json!({
            "query": {
                "term": { "action_id": action_id }
            },
            "sort": [{ "dispatched_at": "desc" }],
            "size": 1
        });

        let resp = self
            .request(reqwest::Method::POST, &path)
            .json(&body)
            .send()
            .await
            .map_err(|e| AuditError::Storage(e.to_string()))?;

        if !resp.status().is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(AuditError::Storage(format!(
                "search by action_id failed: {text}"
            )));
        }

        let search: SearchResponse = resp
            .json()
            .await
            .map_err(|e| AuditError::Serialization(e.to_string()))?;

        Ok(search.hits.hits.into_iter().next().map(|h| h.source))
    }

    async fn get_by_id(&self, id: &str) -> Result<Option<AuditRecord>, AuditError> {
        let encoded_id = encode_es_path_segment(id);
        let path = format!("{}/_doc/{encoded_id}", self.index);

        let resp = self
            .request(reqwest::Method::GET, &path)
            .send()
            .await
            .map_err(|e| AuditError::Storage(e.to_string()))?;

        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }

        if !resp.status().is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(AuditError::Storage(format!("get by id failed: {text}")));
        }

        let get_resp: GetResponse = resp
            .json()
            .await
            .map_err(|e| AuditError::Serialization(e.to_string()))?;

        if get_resp.found {
            Ok(Some(get_resp.source))
        } else {
            Ok(None)
        }
    }

    async fn query(&self, query: &AuditQuery) -> Result<AuditPage, AuditError> {
        let limit = query.effective_limit();
        let cursor = query
            .cursor
            .as_deref()
            .map(AuditCursor::decode)
            .transpose()?;

        let (body, offset) = build_es_search_body(query, cursor.as_ref(), limit)?;
        let path = format!("{}/_search", self.index);

        let resp = self
            .request(reqwest::Method::POST, &path)
            .json(&body)
            .send()
            .await
            .map_err(|e| AuditError::Storage(e.to_string()))?;

        if !resp.status().is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(AuditError::Storage(format!("query failed: {text}")));
        }

        let search: SearchResponse = resp
            .json()
            .await
            .map_err(|e| AuditError::Serialization(e.to_string()))?;

        let mut hits = search.hits.hits;
        let has_more = hits.len() > limit as usize;
        if has_more {
            hits.truncate(limit as usize);
        }
        let last_sort = hits.last().map(|h| h.sort.clone());
        let records: Vec<AuditRecord> = hits.into_iter().map(|h| h.source).collect();

        let next_cursor = if has_more {
            encode_es_next_cursor(last_sort, query.sort_by_sequence_asc)
        } else {
            None
        };

        let total = if cursor.is_none() {
            Some(search.hits.total.unwrap_or_default().value)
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

    async fn cleanup_expired(&self) -> Result<u64, AuditError> {
        let now = Utc::now().to_rfc3339();

        let body = serde_json::json!({
            "query": {
                "bool": {
                    "filter": [
                        { "exists": { "field": "expires_at" } },
                        { "range": { "expires_at": { "lte": now } } }
                    ]
                }
            }
        });

        let path = format!("{}/_delete_by_query", self.index);

        let resp = self
            .request(reqwest::Method::POST, &path)
            .json(&body)
            .send()
            .await
            .map_err(|e| AuditError::Storage(e.to_string()))?;

        if !resp.status().is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(AuditError::Storage(format!(
                "cleanup_expired failed: {text}"
            )));
        }

        let result: DeleteByQueryResponse = resp
            .json()
            .await
            .map_err(|e| AuditError::Serialization(e.to_string()))?;

        tracing::info!(deleted = result.deleted, "expired audit records cleaned up");
        Ok(result.deleted)
    }
}

// ---------------------------------------------------------------------------
// Query builder helpers
// ---------------------------------------------------------------------------

/// Build an Elasticsearch query JSON value from an [`AuditQuery`].
///
/// String filters become `term` clauses inside `bool.must`, while date range
/// filters become `range` clauses inside `bool.filter`.
fn build_es_query(query: &AuditQuery) -> serde_json::Value {
    let mut must_clauses: Vec<serde_json::Value> = Vec::new();
    let mut filter_clauses: Vec<serde_json::Value> = Vec::new();

    // String equality filters.
    let fields: &[(&Option<String>, &str)] = &[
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

    for (value, field) in fields {
        if let Some(v) = value {
            must_clauses.push(serde_json::json!({ "term": { *field: v } }));
        }
    }

    // Date range filters.
    if let Some(from) = query.from {
        filter_clauses.push(serde_json::json!({
            "range": { "dispatched_at": { "gte": from.to_rfc3339() } }
        }));
    }
    if let Some(to) = query.to {
        filter_clauses.push(serde_json::json!({
            "range": { "dispatched_at": { "lte": to.to_rfc3339() } }
        }));
    }

    // Hierarchical tenant authorization scope (server-set). Empty scope is
    // unrestricted; otherwise the record's tenant must be covered by ANY
    // granted pattern `p` — either `tenant == p` or `tenant` is a dot
    // descendant of `p` (prefix `p.`). `serde_json::json!` escapes the
    // string values, so there is no DSL injection. ES `prefix` matches are
    // literal (not LIKE), so we use the raw `format!("{p}.")` prefix.
    if !query.tenant_scope.is_empty() {
        let mut should: Vec<serde_json::Value> = Vec::with_capacity(query.tenant_scope.len() * 2);
        for p in &query.tenant_scope {
            should.push(serde_json::json!({ "term": { "tenant": p } }));
            should.push(serde_json::json!({ "prefix": { "tenant": format!("{p}.") } }));
        }
        filter_clauses.push(serde_json::json!({
            "bool": {
                "should": should,
                "minimum_should_match": 1
            }
        }));
    }

    if must_clauses.is_empty() && filter_clauses.is_empty() {
        serde_json::json!({ "match_all": {} })
    } else {
        serde_json::json!({
            "bool": {
                "must": must_clauses,
                "filter": filter_clauses
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::build_es_query;
    use acteon_audit::record::AuditQuery;

    #[test]
    fn tenant_scope_embeds_should_term_and_prefix_clauses() {
        let query = AuditQuery {
            tenant_scope: vec!["acme".to_owned(), "globex.eu".to_owned()],
            ..Default::default()
        };

        let json = build_es_query(&query);
        let filter = json["bool"]["filter"]
            .as_array()
            .expect("filter clauses present");

        // Exactly one tenant-scope clause (the bool/should group).
        let scope_clause = filter
            .iter()
            .find(|c| c.get("bool").is_some())
            .expect("tenant-scope bool clause present");

        assert_eq!(scope_clause["bool"]["minimum_should_match"], 1);

        let should = scope_clause["bool"]["should"]
            .as_array()
            .expect("should array present");

        // Two clauses per pattern: an exact term plus a dot-descendant prefix.
        assert_eq!(should.len(), 4);
        assert_eq!(
            should[0],
            serde_json::json!({ "term": { "tenant": "acme" } })
        );
        assert_eq!(
            should[1],
            serde_json::json!({ "prefix": { "tenant": "acme." } })
        );
        assert_eq!(
            should[2],
            serde_json::json!({ "term": { "tenant": "globex.eu" } })
        );
        assert_eq!(
            should[3],
            serde_json::json!({ "prefix": { "tenant": "globex.eu." } })
        );
    }

    #[test]
    fn empty_tenant_scope_adds_no_clause() {
        let scoped = build_es_query(&AuditQuery {
            tenant_scope: Vec::new(),
            ..Default::default()
        });

        // Byte-for-byte identical to a fully-default (no-filter) query.
        let baseline = build_es_query(&AuditQuery::default());
        assert_eq!(scoped, baseline);
        // And no `bool`/`should` group sneaks in — it's a bare match_all.
        assert_eq!(scoped, serde_json::json!({ "match_all": {} }));
    }

    #[test]
    fn path_segment_encoding_and_prefix_validation() {
        assert_eq!(
            super::encode_es_path_segment("abc-123_4.5~"),
            "abc-123_4.5~"
        );
        assert_eq!(
            super::encode_es_path_segment("../_search?q=x#y"),
            "..%2F_search%3Fq%3Dx%23y"
        );
        assert!(super::validate_index_prefix("acteon_").is_ok());
        assert!(super::validate_index_prefix("acteon-prod_1").is_ok());
        assert!(super::validate_index_prefix("").is_err());
        assert!(super::validate_index_prefix("../evil").is_err());
        assert!(super::validate_index_prefix("UPPER").is_err());
    }
}
