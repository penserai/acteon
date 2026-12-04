use std::time::Duration;

use async_trait::async_trait;
use aws_sdk_dynamodb::Client;
use aws_sdk_dynamodb::types::AttributeValue;

use acteon_state::error::StateError;
use acteon_state::key::{KeyKind, StateKey};
use acteon_state::store::{BoundedStateScanPage, CasResult, StateScanPage, StateStore};

use crate::config::DynamoConfig;
use crate::table::{build_pk, build_sk};

#[path = "batch.rs"]
mod batch;
#[path = "deletion.rs"]
mod deletion;
#[path = "due.rs"]
mod due;

/// DynamoDB-backed implementation of [`StateStore`].
///
/// Uses a single `DynamoDB` table with composite primary key (`pk`, `sk`).
/// Versioning is tracked via a `version` attribute (numeric). TTL is stored
/// in `expires_at` as epoch seconds and checked on read; `DynamoDB`'s native
/// TTL feature can also be configured on the table for background cleanup.
pub struct DynamoStateStore {
    client: Client,
    table_name: String,
    prefix: String,
}

impl DynamoStateStore {
    async fn delete_version(
        &self,
        key: &StateKey,
        expected_version: u64,
        expected_value: Option<&str>,
    ) -> Result<bool, StateError> {
        // Values can be strings or native numeric counters. Read their exact
        // representation, then include it in the atomic delete predicate. The
        // read alone never authorizes deletion, even if a row is recreated.
        let attribute = if let Some(value) = expected_value {
            let snapshot = self
                .client
                .get_item()
                .table_name(&self.table_name)
                .key("pk", AttributeValue::S(build_pk(&self.prefix, key)))
                .key("sk", AttributeValue::S(build_sk(key)))
                .consistent_read(true)
                .send()
                .await
                .map_err(|e| StateError::Backend(e.to_string()))?;
            match snapshot.item().and_then(|item| item.get("value")) {
                Some(attribute @ (AttributeValue::S(raw) | AttributeValue::N(raw)))
                    if raw == value =>
                {
                    Some(attribute.clone())
                }
                _ => return Ok(false),
            }
        } else {
            None
        };
        let condition = if attribute.is_some() {
            "version = :expected AND #value = :value AND (attribute_not_exists(expires_at) OR expires_at > :now)"
        } else {
            "version = :expected AND (attribute_not_exists(expires_at) OR expires_at > :now)"
        };
        let mut request = self
            .client
            .delete_item()
            .table_name(&self.table_name)
            .key("pk", AttributeValue::S(build_pk(&self.prefix, key)))
            .key("sk", AttributeValue::S(build_sk(key)))
            .condition_expression(condition)
            .expression_attribute_values(
                ":expected",
                AttributeValue::N(expected_version.to_string()),
            )
            .expression_attribute_values(":now", AttributeValue::N(Self::now_epoch().to_string()));
        if let Some(attribute) = attribute {
            request = request
                .expression_attribute_names("#value", "value")
                .expression_attribute_values(":value", attribute);
        }
        match request.send().await {
            Ok(_) => Ok(true),
            Err(error) => {
                let error = error.into_service_error();
                if error.is_conditional_check_failed_exception() {
                    Ok(false)
                } else {
                    Err(StateError::Backend(error.to_string()))
                }
            }
        }
    }

    /// Create a new `DynamoStateStore` from the provided configuration.
    ///
    /// Loads AWS credentials and configuration from the environment and
    /// optionally overrides the endpoint URL for local development.
    ///
    /// # Errors
    ///
    /// Returns [`StateError::Connection`] if the AWS SDK configuration fails.
    pub async fn new(config: &DynamoConfig) -> Result<Self, StateError> {
        let client = build_client(config).await;
        Ok(Self {
            client,
            table_name: config.table_name.clone(),
            prefix: config.key_prefix.clone(),
        })
    }

    /// Create a new `DynamoStateStore` from an existing `DynamoDB` client.
    ///
    /// Useful for sharing a client across the store and lock backends.
    pub fn from_client(client: Client, config: &DynamoConfig) -> Self {
        Self {
            client,
            table_name: config.table_name.clone(),
            prefix: config.key_prefix.clone(),
        }
    }

    /// Return the current epoch seconds.
    fn now_epoch() -> i64 {
        chrono::Utc::now().timestamp()
    }

    /// Compute the `expires_at` epoch seconds from an optional TTL.
    fn expires_at(ttl: Option<Duration>) -> Option<i64> {
        ttl.map(|duration| Self::expires_at_at(chrono::Utc::now(), duration))
    }

    /// Compute a whole-second expiry without shortening the requested TTL.
    ///
    /// `DynamoDB` TTL attributes have one-second precision. Rounding the current
    /// timestamp down before adding a TTL can make a newly written item expire
    /// almost immediately (for example, a one-second TTL written at .9s would
    /// otherwise expire after only .1s). Round up whenever either the current
    /// time or the requested duration has a fractional second so the item lives
    /// for at least the requested duration.
    fn expires_at_at(now: chrono::DateTime<chrono::Utc>, duration: Duration) -> i64 {
        let secs = i64::try_from(duration.as_secs()).unwrap_or(i64::MAX);
        let mut expiry = now.timestamp().saturating_add(secs);
        if duration > Duration::ZERO
            && (now.timestamp_subsec_nanos() > 0 || duration.subsec_nanos() > 0)
        {
            expiry = expiry.saturating_add(1);
        }
        expiry
    }

    /// Check if an item is expired based on its `expires_at` attribute.
    fn is_expired(item: &std::collections::HashMap<String, AttributeValue>) -> bool {
        if let Some(AttributeValue::N(expires_str)) = item.get("expires_at")
            && let Ok(expires_at) = expires_str.parse::<i64>()
        {
            return expires_at <= Self::now_epoch();
        }
        false
    }

    /// Delete an item by its pk and sk.
    async fn delete_item(&self, pk: &str, sk: &str) -> Result<(), StateError> {
        self.client
            .delete_item()
            .table_name(&self.table_name)
            .key("pk", AttributeValue::S(pk.to_owned()))
            .key("sk", AttributeValue::S(sk.to_owned()))
            .send()
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;
        Ok(())
    }
}

#[async_trait]
impl StateStore for DynamoStateStore {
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
        self.commit_deletion_receipt(request).await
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
        let pk = format!("{}:{}", self.prefix, index.name());
        let identity = format!("dynamodb:{}:{pk}", self.table_name);
        let position: Option<String> = due::decode_position(after, &identity, now_ms)?;
        // Legacy negative timestamps are not lexically chronological. A bounded
        // query over their prefix plus a numeric check preserves their meaning.
        let upper = if now_ms < 0 {
            "0".to_owned()
        } else {
            format!("{now_ms:020}~")
        };
        let mut query = self
            .client
            .query()
            .table_name(&self.table_name)
            .key_condition_expression("pk = :pk AND sk < :max_sk")
            .expression_attribute_values(":pk", AttributeValue::S(pk.clone()))
            .expression_attribute_values(":max_sk", AttributeValue::S(upper))
            .consistent_read(true)
            .limit(i32::try_from(limit).expect("validated page limit"));
        if let Some(position) = position {
            query = query
                .exclusive_start_key("pk", AttributeValue::S(pk.clone()))
                .exclusive_start_key("sk", AttributeValue::S(position));
        }
        let response = query
            .send()
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;
        let column = match index {
            DueIndex::Timeout => "expires_at_ms",
            DueIndex::ChainReady => "ready_at_ms",
        };
        let (rows, pointer_requests) = self.filter_due_rows(&pk, response.items()).await?;
        let mut entries = Vec::new();
        for item in &rows {
            if let (Some(AttributeValue::S(key)), Some(AttributeValue::N(deadline))) =
                (item.get("key"), item.get(column))
                && deadline
                    .parse::<i64>()
                    .is_ok_and(|deadline| deadline <= now_ms)
            {
                entries.push((key.clone(), deadline.clone()));
            }
        }
        let next_cursor = response
            .last_evaluated_key()
            .filter(|key| !key.is_empty())
            .map(|key| {
                let Some(AttributeValue::S(sk)) = key.get("sk") else {
                    return Err(StateError::Backend("invalid due continuation".into()));
                };
                due::encode_position(sk, &identity, now_ms)
            })
            .transpose()?;
        Ok(BoundedStateScanPage {
            entries,
            next_cursor,
            examined: usize::try_from(response.scanned_count())
                .map_err(|e| StateError::Backend(e.to_string()))?,
            backend_requests: 1 + pointer_requests,
            index_migration: false,
        })
    }

    async fn check_and_set(
        &self,
        key: &StateKey,
        value: &str,
        ttl: Option<Duration>,
    ) -> Result<bool, StateError> {
        let pk = build_pk(&self.prefix, key);
        let sk = build_sk(key);

        // Replacing an expired item must be one conditional write. A separate
        // delete after reading expiry can erase another caller's fresh value.
        let mut put = self
            .client
            .put_item()
            .table_name(&self.table_name)
            .item("pk", AttributeValue::S(pk))
            .item("sk", AttributeValue::S(sk))
            .item("value", AttributeValue::S(value.to_owned()))
            .item("version", AttributeValue::N("1".to_owned()))
            .condition_expression("attribute_not_exists(pk) OR expires_at <= :now")
            .expression_attribute_values(":now", AttributeValue::N(Self::now_epoch().to_string()));

        if let Some(exp) = Self::expires_at(ttl) {
            put = put.item("expires_at", AttributeValue::N(exp.to_string()));
        }

        let result = put.send().await;

        match result {
            Ok(_) => Ok(true),
            Err(err) => {
                let service_err = err.into_service_error();
                if service_err.is_conditional_check_failed_exception() {
                    Ok(false)
                } else {
                    Err(StateError::Backend(service_err.to_string()))
                }
            }
        }
    }

    async fn get(&self, key: &StateKey) -> Result<Option<String>, StateError> {
        let pk = build_pk(&self.prefix, key);
        let sk = build_sk(key);

        let result = self
            .client
            .get_item()
            .consistent_read(true)
            .table_name(&self.table_name)
            .key("pk", AttributeValue::S(pk))
            .key("sk", AttributeValue::S(sk))
            .send()
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;

        let Some(item) = result.item() else {
            return Ok(None);
        };

        // Check expiry: treat expired items as missing.
        if Self::is_expired(item) {
            return Ok(None);
        }

        match item.get("value") {
            Some(AttributeValue::S(v) | AttributeValue::N(v)) => Ok(Some(v.clone())),
            _ => Ok(None),
        }
    }

    async fn get_versioned(&self, key: &StateKey) -> Result<Option<(String, u64)>, StateError> {
        let pk = build_pk(&self.prefix, key);
        let sk = build_sk(key);
        let result = self
            .client
            .get_item()
            .consistent_read(true)
            .table_name(&self.table_name)
            .key("pk", AttributeValue::S(pk))
            .key("sk", AttributeValue::S(sk))
            .send()
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;
        let Some(item) = result.item() else {
            return Ok(None);
        };
        if Self::is_expired(item) {
            return Ok(None);
        }
        let value = match item.get("value") {
            Some(AttributeValue::S(v) | AttributeValue::N(v)) => v.clone(),
            _ => return Ok(None),
        };
        // `version` is stored as a numeric attribute. Items written by
        // `check_and_set` carry version=1 already; items without a
        // version field (legacy inserts) report version 0 so the
        // first CAS migrates them safely.
        let version = match item.get("version") {
            Some(AttributeValue::N(s)) => s.parse::<u64>().unwrap_or(0),
            _ => 0,
        };
        Ok(Some((value, version)))
    }

    async fn set(
        &self,
        key: &StateKey,
        value: &str,
        ttl: Option<Duration>,
    ) -> Result<(), StateError> {
        let pk = build_pk(&self.prefix, key);
        let sk = build_sk(key);

        // Use UpdateItem with SET to upsert and atomically increment the version.
        let mut update = self
            .client
            .update_item()
            .table_name(&self.table_name)
            .key("pk", AttributeValue::S(pk))
            .key("sk", AttributeValue::S(sk))
            .update_expression("SET #val = :val, version = if_not_exists(version, :zero) + :one")
            .expression_attribute_names("#val", "value")
            .expression_attribute_values(":val", AttributeValue::S(value.to_owned()))
            .expression_attribute_values(":zero", AttributeValue::N("0".to_owned()))
            .expression_attribute_values(":one", AttributeValue::N("1".to_owned()));

        if let Some(exp) = Self::expires_at(ttl) {
            update = update
                .update_expression(
                    "SET #val = :val, version = if_not_exists(version, :zero) + :one, expires_at = :exp",
                )
                .expression_attribute_values(":exp", AttributeValue::N(exp.to_string()));
        } else {
            update = update.update_expression(
                "SET #val = :val, version = if_not_exists(version, :zero) + :one REMOVE expires_at",
            );
        }

        update
            .send()
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;

        Ok(())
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

    async fn delete(&self, key: &StateKey) -> Result<bool, StateError> {
        let pk = build_pk(&self.prefix, key);
        let sk = build_sk(key);

        // First check if the item exists and is not expired.
        let get_result = self
            .client
            .get_item()
            .table_name(&self.table_name)
            .key("pk", AttributeValue::S(pk.clone()))
            .key("sk", AttributeValue::S(sk.clone()))
            .send()
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;

        let Some(item) = get_result.item() else {
            return Ok(false);
        };

        if Self::is_expired(item) {
            // Clean up the expired item but report as not existing.
            self.delete_item(&pk, &sk).await?;
            return Ok(false);
        }

        // Item exists and is not expired, delete it.
        self.delete_item(&pk, &sk).await?;
        Ok(true)
    }

    async fn increment(
        &self,
        key: &StateKey,
        delta: i64,
        ttl: Option<Duration>,
    ) -> Result<i64, StateError> {
        let pk = build_pk(&self.prefix, key);
        let sk = build_sk(key);

        // Conditional replacement supports both string values from set/CAS and
        // numeric counters, and checks i64 overflow before any persistent mutation.
        for _ in 0..64 {
            let snapshot = self
                .client
                .get_item()
                .table_name(&self.table_name)
                .key("pk", AttributeValue::S(pk.clone()))
                .key("sk", AttributeValue::S(sk.clone()))
                .consistent_read(true)
                .send()
                .await
                .map_err(|e| StateError::Backend(e.to_string()))?;
            let item = snapshot.item();
            let expired = item.is_some_and(Self::is_expired);
            let current = match item {
                Some(item) if !expired => parse_counter_value(Some(item))?,
                _ => 0,
            };
            let next = current
                .checked_add(delta)
                .ok_or_else(|| StateError::Backend("counter overflow".into()))?;
            let version = match item.and_then(|item| item.get("version")) {
                Some(AttributeValue::N(value)) => value
                    .parse::<u64>()
                    .map_err(|e| StateError::Serialization(e.to_string()))?,
                None if item.is_none() => 0,
                _ => return Err(StateError::Serialization("invalid counter version".into())),
            };
            let next_version = version
                .checked_add(1)
                .ok_or_else(|| StateError::Backend("counter version overflow".into()))?;
            let mut update = self
                .client
                .update_item()
                .table_name(&self.table_name)
                .key("pk", AttributeValue::S(pk.clone()))
                .key("sk", AttributeValue::S(sk.clone()))
                .expression_attribute_names("#val", "value")
                .expression_attribute_values(":next", AttributeValue::N(next.to_string()))
                .expression_attribute_values(
                    ":version",
                    AttributeValue::N(next_version.to_string()),
                );
            if let Some(item) = item {
                let previous = item
                    .get("value")
                    .cloned()
                    .ok_or_else(|| StateError::Serialization("missing counter value".into()))?;
                update = update
                    .condition_expression("version = :expected AND #val = :previous")
                    .expression_attribute_values(
                        ":expected",
                        AttributeValue::N(version.to_string()),
                    )
                    .expression_attribute_values(":previous", previous);
            } else {
                update = update.condition_expression("attribute_not_exists(pk)");
            }
            let mut expression = "SET #val = :next, version = :version".to_owned();
            if let Some(expiry) = Self::expires_at(ttl) {
                expression.push_str(", expires_at = :expiry");
                update = update
                    .expression_attribute_values(":expiry", AttributeValue::N(expiry.to_string()));
            } else if expired {
                expression.push_str(" REMOVE expires_at");
            }
            match update.update_expression(expression).send().await {
                Ok(_) => return Ok(next),
                Err(error) => {
                    let error = error.into_service_error();
                    if !error.is_conditional_check_failed_exception() {
                        return Err(StateError::Backend(error.to_string()));
                    }
                }
            }
        }
        Err(StateError::Backend(
            "counter update contention limit exceeded".into(),
        ))
    }

    async fn compare_and_swap(
        &self,
        key: &StateKey,
        expected_version: u64,
        new_value: &str,
        ttl: Option<Duration>,
    ) -> Result<CasResult, StateError> {
        let pk = build_pk(&self.prefix, key);
        let sk = build_sk(key);

        // Expired rows can remain until DynamoDB's asynchronous TTL sweep.
        // Fence them in the same conditional write as the version check.
        let mut update = self
            .client
            .update_item()
            .table_name(&self.table_name)
            .key("pk", AttributeValue::S(pk.clone()))
            .key("sk", AttributeValue::S(sk.clone()))
            .condition_expression(
                "version = :expected AND (attribute_not_exists(expires_at) OR expires_at > :now)",
            )
            .expression_attribute_values(":now", AttributeValue::N(Self::now_epoch().to_string()))
            .expression_attribute_names("#val", "value")
            .expression_attribute_values(
                ":expected",
                AttributeValue::N(expected_version.to_string()),
            )
            .expression_attribute_values(":new_val", AttributeValue::S(new_value.to_owned()))
            .expression_attribute_values(":one", AttributeValue::N("1".to_owned()));

        if let Some(exp) = Self::expires_at(ttl) {
            update = update
                .update_expression(
                    "SET #val = :new_val, version = version + :one, expires_at = :exp",
                )
                .expression_attribute_values(":exp", AttributeValue::N(exp.to_string()));
        } else {
            update = update.update_expression(
                "SET #val = :new_val, version = version + :one REMOVE expires_at",
            );
        }

        let result = update.send().await;

        match result {
            Ok(_) => Ok(CasResult::Ok),
            Err(err) => {
                let service_err = err.into_service_error();
                if service_err.is_conditional_check_failed_exception() {
                    // Read current state for the conflict response.
                    let get_result = self
                        .client
                        .get_item()
                        .consistent_read(true)
                        .table_name(&self.table_name)
                        .key("pk", AttributeValue::S(pk))
                        .key("sk", AttributeValue::S(sk))
                        .send()
                        .await
                        .map_err(|e| StateError::Backend(e.to_string()))?;

                    let (current_value, current_version) = match get_result.item() {
                        Some(item) if !Self::is_expired(item) => {
                            let val = match item.get("value") {
                                Some(AttributeValue::S(v) | AttributeValue::N(v)) => {
                                    Some(v.clone())
                                }
                                _ => None,
                            };
                            let ver = match item.get("version") {
                                Some(AttributeValue::N(n)) => n.parse::<u64>().unwrap_or(0),
                                _ => 0,
                            };
                            (val, ver)
                        }
                        _ => (None, 0),
                    };

                    Ok(CasResult::Conflict {
                        current_value,
                        current_version,
                    })
                } else {
                    Err(StateError::Backend(service_err.to_string()))
                }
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
        let pk = format!("{}:{}:{}", self.prefix, namespace, tenant);
        let sk_prefix = match prefix {
            Some(p) => format!("{kind}:{p}"),
            None => format!("{kind}:"),
        };

        let now_epoch = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());

        let mut results = Vec::new();
        let mut exclusive_start_key = None;

        loop {
            let mut query = self
                .client
                .query()
                .table_name(&self.table_name)
                .consistent_read(true)
                .key_condition_expression("pk = :pk AND begins_with(sk, :sk_prefix)")
                .expression_attribute_values(":pk", AttributeValue::S(pk.clone()))
                .expression_attribute_values(":sk_prefix", AttributeValue::S(sk_prefix.clone()))
                .expression_attribute_values(":now", AttributeValue::N(now_epoch.to_string()))
                .filter_expression("attribute_not_exists(expires_at) OR expires_at > :now");

            if let Some(key) = exclusive_start_key {
                query = query.set_exclusive_start_key(Some(key));
            }

            let response = query
                .send()
                .await
                .map_err(|e| StateError::Backend(e.to_string()))?;

            for item in response.items() {
                let key = match item.get("sk") {
                    Some(AttributeValue::S(s)) => format!("{namespace}:{tenant}:{s}"),
                    _ => continue,
                };
                let value = match item.get("value") {
                    Some(AttributeValue::S(v) | AttributeValue::N(v)) => v.clone(),
                    _ => continue,
                };
                results.push((key, value));
            }

            exclusive_start_key = response.last_evaluated_key().cloned();
            if exclusive_start_key.is_none() {
                break;
            }
        }

        Ok(results)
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
        // Preserve legacy fill-to-limit semantics; recovery uses the explicitly
        // bounded entry point and never enters this compatibility loop.
        let mut entries = Vec::new();
        let mut cursor = after.map(str::to_owned);
        loop {
            let page = self
                .scan_keys_page_bounded(
                    namespace,
                    tenant,
                    kind.clone(),
                    prefix,
                    cursor.as_deref(),
                    (limit + 1 - entries.len()).min(1_000),
                )
                .await?;
            entries.extend(page.entries);
            cursor = page.next_cursor;
            if entries.len() > limit || cursor.is_none() {
                break;
            }
        }
        let has_more = entries.len() > limit;
        entries.truncate(limit);
        let next_cursor = has_more.then(|| entries[entries.len() - 1].0.clone());
        Ok(StateScanPage {
            entries,
            next_cursor,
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
        let canonical_scope = format!("{namespace}:{tenant}:");
        let canonical_prefix = match prefix {
            Some(prefix) => format!("{canonical_scope}{kind}:{prefix}"),
            None => format!("{canonical_scope}{kind}:"),
        };
        if after.is_some_and(|cursor| !cursor.starts_with(&canonical_prefix)) {
            return Err(StateError::Backend("invalid state scan page cursor".into()));
        }
        let pk = format!("{}:{namespace}:{tenant}", self.prefix);
        let sk_prefix = match prefix {
            Some(prefix) => format!("{kind}:{prefix}"),
            None => format!("{kind}:"),
        };
        let now_epoch = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_secs());
        let exclusive_start_key = after.map(|cursor| {
            std::collections::HashMap::from([
                ("pk".into(), AttributeValue::S(pk.clone())),
                (
                    "sk".into(),
                    AttributeValue::S(
                        cursor
                            .strip_prefix(&canonical_scope)
                            .expect("validated scoped cursor")
                            .into(),
                    ),
                ),
            ])
        });
        let mut query = self
            .client
            .query()
            .table_name(&self.table_name)
            .consistent_read(true)
            .key_condition_expression("pk = :pk AND begins_with(sk, :sk_prefix)")
            .expression_attribute_values(":pk", AttributeValue::S(pk))
            .expression_attribute_values(":sk_prefix", AttributeValue::S(sk_prefix))
            .expression_attribute_values(":now", AttributeValue::N(now_epoch.to_string()))
            .filter_expression("attribute_not_exists(expires_at) OR expires_at > :now")
            .limit(i32::try_from(limit).expect("validated page limit"));
        if let Some(key) = exclusive_start_key {
            query = query.set_exclusive_start_key(Some(key));
        }
        let response = query
            .send()
            .await
            .map_err(|error| StateError::Backend(error.to_string()))?;
        let mut entries = Vec::new();
        for item in response.items() {
            let Some(AttributeValue::S(sk)) = item.get("sk") else {
                continue;
            };
            let value = match item.get("value") {
                Some(AttributeValue::S(value) | AttributeValue::N(value)) => value.clone(),
                _ => continue,
            };
            entries.push((format!("{namespace}:{tenant}:{sk}"), value));
        }
        let next_cursor = response
            .last_evaluated_key()
            .filter(|key| !key.is_empty())
            .map(|key| match key.get("sk") {
                Some(AttributeValue::S(sk)) => Ok(format!("{namespace}:{tenant}:{sk}")),
                _ => Err(StateError::Backend("invalid DynamoDB page cursor".into())),
            })
            .transpose()?;
        let examined = usize::try_from(response.scanned_count())
            .map_err(|e| StateError::Backend(e.to_string()))?;
        Ok(BoundedStateScanPage {
            entries,
            next_cursor,
            examined,
            backend_requests: 1,
            index_migration: false,
        })
    }

    async fn scan_keys_by_kind(&self, kind: KeyKind) -> Result<Vec<(String, String)>, StateError> {
        // For DynamoDB, we need to scan the entire table and filter by kind.
        // This is expensive but necessary for global scans.
        let sk_prefix = format!("{kind}:");
        let pk_prefix = format!("{}:", self.prefix);

        let now_epoch = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());

        let mut results = Vec::new();
        let mut exclusive_start_key = None;

        loop {
            let mut scan = self
                .client
                .scan()
                .table_name(&self.table_name)
                .consistent_read(true)
                .filter_expression(
                    "begins_with(pk, :pk_prefix) AND begins_with(sk, :sk_prefix) AND \
                     (attribute_not_exists(expires_at) OR expires_at > :now)",
                )
                .expression_attribute_values(":sk_prefix", AttributeValue::S(sk_prefix.clone()))
                .expression_attribute_values(":pk_prefix", AttributeValue::S(pk_prefix.clone()))
                .expression_attribute_values(":now", AttributeValue::N(now_epoch.to_string()));

            if let Some(key) = exclusive_start_key {
                scan = scan.set_exclusive_start_key(Some(key));
            }

            let response = scan
                .send()
                .await
                .map_err(|e| StateError::Backend(e.to_string()))?;

            for item in response.items() {
                // Extract pk to get namespace:tenant
                let pk = match item.get("pk") {
                    Some(AttributeValue::S(s)) => s.clone(),
                    _ => continue,
                };
                // pk format: {prefix}:{namespace}:{tenant}
                // Strip the prefix to get namespace:tenant
                let Some(ns_tenant) = pk.strip_prefix(&pk_prefix) else {
                    continue;
                };

                let sk = match item.get("sk") {
                    Some(AttributeValue::S(s)) => s.clone(),
                    _ => continue,
                };
                let value = match item.get("value") {
                    Some(AttributeValue::S(v) | AttributeValue::N(v)) => v.clone(),
                    _ => continue,
                };

                // Reconstruct the key as namespace:tenant:kind:id
                let key = format!("{ns_tenant}:{sk}");
                results.push((key, value));
            }

            exclusive_start_key = response.last_evaluated_key().cloned();
            if exclusive_start_key.is_none() {
                break;
            }
        }

        Ok(results)
    }

    async fn scan_keys_by_kind_page(
        &self,
        kind: KeyKind,
        after: Option<&str>,
        limit: usize,
    ) -> Result<StateScanPage, StateError> {
        self.scan_keys_by_kind_page_bounded(kind, after, limit)
            .await
            .map(Into::into)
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
        if !(1..=1_000).contains(&limit) {
            return Err(StateError::Backend("invalid state scan page limit".into()));
        }
        let exclusive_start_key = after
            .map(|cursor| {
                let [cursor_prefix, cursor_kind, pk, sk]: [String; 4] =
                    serde_json::from_str(cursor).map_err(|_| {
                        StateError::Backend("invalid state scan page cursor".into())
                    })?;
                if cursor_prefix != self.prefix
                    || cursor_kind != kind.to_string()
                    || pk.is_empty()
                    || sk.is_empty()
                    || pk.len() > 2_048
                    || sk.len() > 1_024
                {
                    return Err(StateError::Backend("invalid state scan page cursor".into()));
                }
                Ok(std::collections::HashMap::from([
                    ("pk".into(), AttributeValue::S(pk)),
                    ("sk".into(), AttributeValue::S(sk)),
                ]))
            })
            .transpose()?;
        let sk_prefix = format!("{kind}:");
        let pk_prefix = format!("{}:", self.prefix);
        let now_epoch = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_secs());
        let mut scan = self
            .client
            .scan()
            .table_name(&self.table_name)
            .consistent_read(true)
            .filter_expression(
                "begins_with(pk, :pk_prefix) AND begins_with(sk, :sk_prefix) AND \
                 (attribute_not_exists(expires_at) OR expires_at > :now)",
            )
            .expression_attribute_values(":pk_prefix", AttributeValue::S(pk_prefix))
            .expression_attribute_values(":sk_prefix", AttributeValue::S(sk_prefix))
            .expression_attribute_values(":now", AttributeValue::N(now_epoch.to_string()))
            .limit(
                i32::try_from(limit)
                    .map_err(|_| StateError::Backend("invalid state scan page limit".into()))?,
            );
        if let Some(key) = exclusive_start_key {
            scan = scan.set_exclusive_start_key(Some(key));
        }
        let response = scan
            .send()
            .await
            .map_err(|error| StateError::Backend(error.to_string()))?;
        let mut entries = Vec::new();
        for item in response.items() {
            let Some(AttributeValue::S(pk)) = item.get("pk") else {
                continue;
            };
            let Some(AttributeValue::S(sk)) = item.get("sk") else {
                continue;
            };
            let value = match item.get("value") {
                Some(AttributeValue::S(value) | AttributeValue::N(value)) => value.clone(),
                _ => continue,
            };
            let namespace_tenant = pk
                .strip_prefix(&format!("{}:", self.prefix))
                .ok_or_else(|| StateError::Backend("invalid state row prefix".into()))?;
            entries.push((format!("{namespace_tenant}:{sk}"), value));
        }
        let next_cursor = response
            .last_evaluated_key()
            .filter(|key| !key.is_empty())
            .map(|key| {
                let pk = match key.get("pk") {
                    Some(AttributeValue::S(value)) => value.clone(),
                    _ => return Err(StateError::Backend("invalid DynamoDB page cursor".into())),
                };
                let sk = match key.get("sk") {
                    Some(AttributeValue::S(value)) => value.clone(),
                    _ => return Err(StateError::Backend("invalid DynamoDB page cursor".into())),
                };
                serde_json::to_string(&[self.prefix.clone(), kind.to_string(), pk, sk])
                    .map_err(|error| StateError::Serialization(error.to_string()))
            })
            .transpose()?;
        let examined = usize::try_from(response.scanned_count())
            .map_err(|e| StateError::Backend(e.to_string()))?;
        Ok(BoundedStateScanPage {
            entries,
            next_cursor,
            examined,
            backend_requests: 1,
            index_migration: false,
        })
    }

    async fn index_timeout(&self, key: &StateKey, expires_at_ms: i64) -> Result<(), StateError> {
        self.replace_due(
            acteon_state::DueIndex::Timeout,
            &key.canonical(),
            Some(expires_at_ms),
        )
        .await
    }

    async fn remove_timeout_index(&self, key: &StateKey) -> Result<(), StateError> {
        self.replace_due(acteon_state::DueIndex::Timeout, &key.canonical(), None)
            .await
    }

    async fn get_expired_timeouts(&self, now_ms: i64) -> Result<Vec<String>, StateError> {
        self.all_due(acteon_state::DueIndex::Timeout, now_ms).await
    }

    async fn index_chain_ready(&self, key: &StateKey, ready_at_ms: i64) -> Result<(), StateError> {
        self.replace_due(
            acteon_state::DueIndex::ChainReady,
            &key.canonical(),
            Some(ready_at_ms),
        )
        .await
    }

    async fn remove_chain_ready_index(&self, key: &StateKey) -> Result<(), StateError> {
        self.replace_due(acteon_state::DueIndex::ChainReady, &key.canonical(), None)
            .await
    }

    async fn get_ready_chains(&self, now_ms: i64) -> Result<Vec<String>, StateError> {
        self.all_due(acteon_state::DueIndex::ChainReady, now_ms)
            .await
    }
}

/// Parse the counter value from an `UpdateItem` response.
fn parse_counter_value(
    attrs: Option<&std::collections::HashMap<String, AttributeValue>>,
) -> Result<i64, StateError> {
    let attrs = attrs
        .ok_or_else(|| StateError::Backend("UpdateItem did not return attributes".to_owned()))?;

    match attrs.get("value") {
        Some(AttributeValue::N(n) | AttributeValue::S(n)) => n
            .parse::<i64>()
            .map_err(|e| StateError::Serialization(e.to_string())),
        _ => Err(StateError::Backend(
            "counter value attribute missing or wrong type".to_owned(),
        )),
    }
}

/// Build an AWS `DynamoDB` [`Client`] from the provided configuration.
///
/// Uses the standard AWS SDK environment credential chain and optionally
/// overrides the endpoint URL for local development.
pub async fn build_client(config: &DynamoConfig) -> Client {
    let mut aws_config =
        aws_config::from_env().region(aws_config::Region::new(config.region.clone()));

    if let Some(endpoint) = &config.endpoint_url {
        aws_config = aws_config.endpoint_url(endpoint);
    }

    let sdk_config = aws_config.load().await;
    Client::new(&sdk_config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    #[test]
    fn ttl_expiry_rounds_up_fractional_seconds() {
        let exact = Utc.timestamp_opt(1_700_000_000, 0).unwrap();
        assert_eq!(
            DynamoStateStore::expires_at_at(exact, Duration::from_secs(1)),
            1_700_000_001
        );
        assert_eq!(
            DynamoStateStore::expires_at_at(
                Utc.timestamp_opt(1_700_000_000, 900_000_000).unwrap(),
                Duration::from_secs(1),
            ),
            1_700_000_002
        );
        assert_eq!(
            DynamoStateStore::expires_at_at(exact, Duration::from_millis(1)),
            1_700_000_001
        );
        assert_eq!(
            DynamoStateStore::expires_at_at(
                Utc.timestamp_opt(1_700_000_000, 900_000_000).unwrap(),
                Duration::ZERO,
            ),
            1_700_000_000
        );
    }
}

#[cfg(test)]
#[path = "scan_consistency_tests.rs"]
mod scan_consistency_tests;

#[cfg(all(test, feature = "integration"))]
mod integration_tests {
    use super::*;
    use crate::config::DynamoConfig;
    use crate::table::create_table;

    fn test_config() -> DynamoConfig {
        DynamoConfig {
            table_name: std::env::var("DYNAMODB_TABLE")
                .unwrap_or_else(|_| "acteon_state_test".to_owned()),
            endpoint_url: Some(
                std::env::var("DYNAMODB_ENDPOINT")
                    .unwrap_or_else(|_| "http://localhost:8000".to_owned()),
            ),
            key_prefix: format!("test-{}", uuid::Uuid::new_v4()),
            ..DynamoConfig::default()
        }
    }

    #[tokio::test]
    async fn bounded_scan_counts_expired_candidates_without_refilling() {
        let config = test_config();
        let store = DynamoStateStore::new(&config).await.unwrap();
        create_table(&store.client, &store.table_name)
            .await
            .unwrap();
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
            assert!(page.examined <= 16);
            assert_eq!(page.backend_requests, 1);
        }
    }

    #[tokio::test]
    async fn store_conformance() {
        let config = test_config();
        let store = DynamoStateStore::new(&config)
            .await
            .expect("client creation should succeed");
        create_table(&store.client, &store.table_name)
            .await
            .expect("table creation should succeed");
        acteon_state::testing::run_store_conformance_tests(&store)
            .await
            .expect("conformance tests should pass");
        acteon_state::testing::run_bounded_scan_conformance_tests(&store)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn global_scans_isolate_storage_prefixes() {
        let config = test_config();
        let own = DynamoStateStore::new(&config).await.unwrap();
        let other = DynamoStateStore::new(&DynamoConfig {
            key_prefix: format!("other-{}", uuid::Uuid::new_v4()),
            ..config
        })
        .await
        .unwrap();
        create_table(&own.client, &own.table_name).await.unwrap();
        let key = StateKey::new(
            "ns",
            "tenant",
            KeyKind::Custom(format!("isolation-{}", uuid::Uuid::new_v4())),
            "id",
        );
        own.set(&key, "own", None).await.unwrap();
        other.set(&key, "foreign", None).await.unwrap();
        let expected = vec![(key.canonical(), "own".to_owned())];
        assert_eq!(
            own.scan_keys_by_kind(key.kind.clone()).await.unwrap(),
            expected
        );
        for bounded in [false, true] {
            let mut cursor = None;
            let mut entries = Vec::new();
            for _ in 0..10_000 {
                let page: StateScanPage = if bounded {
                    own.scan_keys_by_kind_page_bounded(key.kind.clone(), cursor.as_deref(), 1000)
                        .await
                        .unwrap()
                        .into()
                } else {
                    own.scan_keys_by_kind_page(key.kind.clone(), cursor.as_deref(), 1000)
                        .await
                        .unwrap()
                };
                entries.extend(page.entries);
                cursor = page.next_cursor;
                if cursor.is_none() {
                    break;
                }
            }
            assert!(cursor.is_none());
            assert_eq!(entries, expected);
        }
        own.delete(&key).await.unwrap();
        other.delete(&key).await.unwrap();
    }

    #[tokio::test]
    async fn expired_create_only_record_has_one_concurrent_replacement() {
        let store = std::sync::Arc::new(DynamoStateStore::new(&test_config()).await.unwrap());
        create_table(&store.client, &store.table_name)
            .await
            .unwrap();
        let key = StateKey::new(
            "ns",
            "tenant",
            acteon_state::KeyKind::State,
            "expired-create",
        );
        assert!(
            store
                .check_and_set(&key, "expired", Some(Duration::ZERO))
                .await
                .unwrap()
        );
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(32));
        let mut contenders = tokio::task::JoinSet::new();
        for id in 0..32 {
            let store = store.clone();
            let key = key.clone();
            let barrier = barrier.clone();
            contenders.spawn(async move {
                barrier.wait().await;
                let value = id.to_string();
                let created = store.check_and_set(&key, &value, None).await.unwrap();
                (created, value)
            });
        }
        let mut winners = Vec::new();
        while let Some(result) = contenders.join_next().await {
            let (created, value) = result.unwrap();
            if created {
                winners.push(value);
            }
        }
        assert_eq!(winners.len(), 1, "expired replacement must be atomic");
        assert_eq!(store.get(&key).await.unwrap(), winners.pop());
    }
}
