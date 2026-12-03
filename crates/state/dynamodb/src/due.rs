//! Time-ordered hints with a per-key transactional pointer. Legacy rows are
//! adopted lazily: absent pointers keep them visible, while a replacement or
//! removal fences them out. Bounded reads prune superseded rows as they encounter
//! them. Pointer tombstones must remain until legacy migration is complete.

use std::collections::{HashMap, HashSet};

use acteon_state::{DueIndex, StateError};
use aws_sdk_dynamodb::types::{AttributeValue, Delete, KeysAndAttributes, Put, TransactWriteItem};

use super::DynamoStateStore;

type Item = HashMap<String, AttributeValue>;

fn string(item: &Item, field: &str) -> Option<String> {
    item.get(field).and_then(|value| value.as_s().ok()).cloned()
}

fn pointer_pk(partition: &str) -> String {
    // Keep this outside the two-segment namespace/tenant state partition shape.
    format!("{partition}#pointers")
}

fn item_key(pk: &str, sk: &str) -> Item {
    HashMap::from([
        ("pk".into(), AttributeValue::S(pk.into())),
        ("sk".into(), AttributeValue::S(sk.into())),
    ])
}

impl DynamoStateStore {
    /// At most five read/transaction attempts, independent of index population.
    /// Each transaction replaces the pointer, adds the new row, and removes the
    /// previous row atomically. A lost response cannot expose a missing hint.
    pub(super) async fn replace_due(
        &self,
        index: DueIndex,
        canonical: &str,
        deadline: Option<i64>,
    ) -> Result<(), StateError> {
        let partition = format!("{}:{}", self.prefix, index.name());
        for _ in 0..5 {
            let snapshot = self
                .client
                .get_item()
                .table_name(&self.table_name)
                .set_key(Some(item_key(&pointer_pk(&partition), canonical)))
                .consistent_read(true)
                .send()
                .await
                .map_err(|error| StateError::Backend(error.to_string()))?;
            if self
                .replace_due_snapshot(index, canonical, deadline, snapshot.item())
                .await?
            {
                return Ok(());
            }
        }
        Err(StateError::Backend(
            "due-index update contention; retry required".into(),
        ))
    }

    async fn replace_due_snapshot(
        &self,
        index: DueIndex,
        canonical: &str,
        deadline: Option<i64>,
        snapshot: Option<&Item>,
    ) -> Result<bool, StateError> {
        let partition = format!("{}:{}", self.prefix, index.name());
        let generation = uuid::Uuid::new_v4().to_string();
        let next = deadline.map(|time| format!("{time:020}#{canonical}"));
        let previous = snapshot.and_then(|row| string(row, "target"));
        let mut pointer = Put::builder()
            .table_name(&self.table_name)
            .set_item(Some(item_key(&pointer_pk(&partition), canonical)))
            .item("generation", AttributeValue::S(generation.clone()));
        if let Some(snapshot) = snapshot {
            let expected = string(snapshot, "generation").ok_or_else(|| {
                StateError::Backend("invalid due-index pointer generation".into())
            })?;
            pointer = pointer
                .condition_expression("generation = :expected")
                .expression_attribute_values(":expected", AttributeValue::S(expected));
        } else {
            pointer = pointer.condition_expression("attribute_not_exists(pk)");
        }
        if let Some(next) = &next {
            pointer = pointer.item("target", AttributeValue::S(next.clone()));
        }
        let mut transaction = self
            .client
            .transact_write_items()
            .client_request_token(&generation)
            .transact_items(
                TransactWriteItem::builder()
                    .put(
                        pointer
                            .build()
                            .map_err(|error| StateError::Backend(error.to_string()))?,
                    )
                    .build(),
            );
        if let (Some(next), Some(deadline)) = (&next, deadline) {
            let column = match index {
                DueIndex::Timeout => "expires_at_ms",
                DueIndex::ChainReady => "ready_at_ms",
            };
            let row = Put::builder()
                .table_name(&self.table_name)
                .set_item(Some(item_key(&partition, next)))
                .item("key", AttributeValue::S(canonical.into()))
                .item(column, AttributeValue::N(deadline.to_string()))
                .item("due_generation", AttributeValue::S(generation))
                .build()
                .map_err(|error| StateError::Backend(error.to_string()))?;
            transaction = transaction.transact_items(TransactWriteItem::builder().put(row).build());
        }
        if let Some(previous) = previous.filter(|previous| Some(previous) != next.as_ref()) {
            let delete = Delete::builder()
                .table_name(&self.table_name)
                .set_key(Some(item_key(&partition, &previous)))
                .build()
                .map_err(|error| StateError::Backend(error.to_string()))?;
            transaction =
                transaction.transact_items(TransactWriteItem::builder().delete(delete).build());
        }
        match transaction.send().await {
            Ok(_) => Ok(true),
            Err(error) => {
                let error = error.into_service_error();
                if let aws_sdk_dynamodb::operation::transact_write_items::TransactWriteItemsError::TransactionCanceledException(cancelled) = &error
                    && cancelled.cancellation_reasons().iter().any(|reason| matches!(reason.code(), Some("ConditionalCheckFailed" | "TransactionConflict"))) {
                    return Ok(false);
                }
                Err(StateError::Backend(error.to_string()))
            }
        }
    }

    /// Validate at most one page against its pointers. Do not retry unprocessed
    /// batch reads here: fail without advancing the caller's cursor instead.
    pub(super) async fn filter_due_rows(
        &self,
        partition: &str,
        rows: &[Item],
    ) -> Result<(Vec<Item>, usize), StateError> {
        let canonical: HashSet<_> = rows.iter().filter_map(|row| string(row, "key")).collect();
        let canonical: Vec<_> = canonical.into_iter().collect();
        let mut pointers = HashMap::new();
        let mut invalid = HashSet::new();
        let mut requests = 0;
        for chunk in canonical.chunks(100) {
            let keys = KeysAndAttributes::builder()
                .consistent_read(true)
                .set_keys(Some(
                    chunk
                        .iter()
                        .map(|key| item_key(&pointer_pk(partition), key))
                        .collect(),
                ))
                .build()
                .map_err(|error| StateError::Backend(error.to_string()))?;
            let response = self
                .client
                .batch_get_item()
                .request_items(&self.table_name, keys)
                .send()
                .await
                .map_err(|error| StateError::Backend(error.to_string()))?;
            requests += 1;
            if response
                .unprocessed_keys()
                .is_some_and(|keys| keys.values().any(|batch| !batch.keys().is_empty()))
            {
                return Err(StateError::Backend(
                    "due-index pointer batch incomplete; retry page".into(),
                ));
            }
            if let Some(items) = response
                .responses()
                .and_then(|tables| tables.get(&self.table_name))
            {
                for item in items {
                    if string(item, "generation").is_none()
                        || item
                            .get("target")
                            .is_some_and(|target| !matches!(target, AttributeValue::S(_)))
                    {
                        if let Some(key) = string(item, "sk") {
                            tracing::warn!(%key, "invalid due-index pointer; hint retained for repair");
                            invalid.insert(key);
                        }
                        continue;
                    }
                    if let Some(key) = string(item, "sk") {
                        pointers.insert(key, item.clone());
                    }
                }
            }
        }
        let mut live = Vec::new();
        for row in rows {
            let Some(key) = string(row, "key") else {
                continue;
            };
            if invalid.contains(&key) {
                continue;
            }
            let Some(sk) = string(row, "sk") else {
                continue;
            };
            let generation = string(row, "due_generation");
            let current = pointers.get(&key).map_or(generation.is_none(), |pointer| {
                string(pointer, "target").as_deref() == Some(sk.as_str())
                    && string(pointer, "generation") == generation
            });
            if current {
                live.push(row.clone());
            } else {
                // The same timestamp/key can be reused by a concurrent writer.
                // Its new generation must survive cleanup of our stale snapshot.
                let mut delete = self
                    .client
                    .delete_item()
                    .table_name(&self.table_name)
                    .set_key(Some(item_key(partition, &sk)));
                delete = if let Some(generation) = generation {
                    delete
                        .condition_expression("due_generation = :generation")
                        .expression_attribute_values(":generation", AttributeValue::S(generation))
                } else {
                    delete.condition_expression("attribute_not_exists(due_generation)")
                };
                requests += 1;
                if let Err(error) = delete.send().await {
                    let error = error.into_service_error();
                    if !error.is_conditional_check_failed_exception() {
                        return Err(StateError::Backend(error.to_string()));
                    }
                }
            }
        }
        Ok((live, requests))
    }

    pub(super) async fn all_due(
        &self,
        index: DueIndex,
        horizon: i64,
    ) -> Result<Vec<String>, StateError> {
        use acteon_state::StateStore;
        let mut result = Vec::new();
        let mut cursor = None;
        loop {
            let page = self
                .scan_due_page_bounded(index, horizon, cursor.as_deref(), 1000)
                .await?;
            result.extend(page.entries.into_iter().map(|(key, _)| key));
            cursor = page.next_cursor;
            if cursor.is_none() {
                return Ok(result);
            }
        }
    }
}

#[cfg(all(test, feature = "integration"))]
mod tests {
    use acteon_state::StateStore;

    use super::*;
    use crate::{DynamoConfig, create_table};

    async fn store() -> DynamoStateStore {
        let config = DynamoConfig {
            table_name: std::env::var("DYNAMODB_TABLE")
                .unwrap_or_else(|_| "acteon_state_test".into()),
            endpoint_url: Some(
                std::env::var("DYNAMODB_ENDPOINT")
                    .unwrap_or_else(|_| "http://localhost:8000".into()),
            ),
            key_prefix: format!("due-test-{}", uuid::Uuid::new_v4()),
            ..DynamoConfig::default()
        };
        let store = DynamoStateStore::new(&config).await.unwrap();
        create_table(&store.client, &store.table_name)
            .await
            .unwrap();
        store
    }

    fn partition(store: &DynamoStateStore, index: DueIndex) -> String {
        format!("{}:{}", store.prefix, index.name())
    }

    async fn pointer(store: &DynamoStateStore, index: DueIndex, key: &str) -> Item {
        store
            .client
            .get_item()
            .table_name(&store.table_name)
            .set_key(Some(item_key(&pointer_pk(&partition(store, index)), key)))
            .consistent_read(true)
            .send()
            .await
            .unwrap()
            .item
            .unwrap()
    }

    async fn rows(store: &DynamoStateStore, index: DueIndex) -> Vec<Item> {
        store
            .client
            .query()
            .table_name(&store.table_name)
            .key_condition_expression("pk = :pk")
            .expression_attribute_values(":pk", AttributeValue::S(partition(store, index)))
            .consistent_read(true)
            .send()
            .await
            .unwrap()
            .items
            .unwrap_or_default()
    }

    async fn legacy(store: &DynamoStateStore, index: DueIndex, key: &str, deadline: i64) {
        let column = match index {
            DueIndex::Timeout => "expires_at_ms",
            DueIndex::ChainReady => "ready_at_ms",
        };
        store
            .client
            .put_item()
            .table_name(&store.table_name)
            .set_item(Some(item_key(
                &partition(store, index),
                &format!("{deadline:020}#{key}"),
            )))
            .item("key", AttributeValue::S(key.into()))
            .item(column, AttributeValue::N(deadline.to_string()))
            .send()
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn stale_transactions_cannot_remove_or_replace_newer_hints() {
        let store = store().await;
        for index in [DueIndex::Timeout, DueIndex::ChainReady] {
            let key = "ns:tenant:state:race";
            store.replace_due(index, key, Some(1000)).await.unwrap();
            let old = pointer(&store, index, key).await;
            store.replace_due(index, key, Some(2000)).await.unwrap();
            for deadline in [None, Some(3000)] {
                assert!(
                    !store
                        .replace_due_snapshot(index, key, deadline, Some(&old))
                        .await
                        .unwrap()
                );
                assert_eq!(store.all_due(index, i64::MAX).await.unwrap(), [key]);
                let rows = rows(&store, index).await;
                assert_eq!(
                    rows.len(),
                    1,
                    "failed transaction must not partially add or remove hints"
                );
                assert!(
                    string(&rows[0], "sk")
                        .unwrap()
                        .starts_with("00000000000000002000#")
                );
            }
            store.replace_due(index, key, None).await.unwrap();
            store.replace_due(index, key, Some(1000)).await.unwrap();
            assert!(
                !store
                    .replace_due_snapshot(index, key, None, Some(&old))
                    .await
                    .unwrap()
            );
            assert_eq!(store.all_due(index, i64::MAX).await.unwrap(), [key]);
        }
    }

    #[tokio::test]
    async fn stale_page_cleanup_preserves_reused_deadlines_and_legacy_adoption() {
        let store = store().await;
        for index in [DueIndex::Timeout, DueIndex::ChainReady] {
            let key = "ns:tenant:state:recreated";
            legacy(&store, index, key, 1000).await;
            let legacy_rows = rows(&store, index).await;
            assert_eq!(store.all_due(index, 1000).await.unwrap(), [key]);
            store.replace_due(index, key, Some(1000)).await.unwrap();
            let old = rows(&store, index).await;
            store.replace_due(index, key, Some(2000)).await.unwrap();
            store.replace_due(index, key, Some(1000)).await.unwrap();
            for stale in [&legacy_rows, &old] {
                let (live, requests) = store
                    .filter_due_rows(&partition(&store, index), stale)
                    .await
                    .unwrap();
                assert_eq!(live.len(), 0);
                assert_eq!(
                    requests, 2,
                    "one pointer batch and one fenced cleanup attempt"
                );
                assert_eq!(store.all_due(index, 1000).await.unwrap(), [key]);
            }
        }
    }

    #[tokio::test]
    async fn legacy_cleanup_is_bounded_and_removal_tombstones_survive_restarts() {
        let store = store().await;
        for index in [DueIndex::Timeout, DueIndex::ChainReady] {
            let key = "ns:tenant:state:legacy";
            for deadline in 0..7 {
                legacy(&store, index, key, deadline).await;
            }
            store.replace_due(index, key, Some(20)).await.unwrap();
            assert_eq!(
                rows(&store, index).await.len(),
                8,
                "mutation must leave legacy cleanup to bounded pages"
            );
            let mut cursor = None;
            let mut examined = 0;
            for _ in 0..10 {
                let page = store
                    .scan_due_page_bounded(index, 10, cursor.as_deref(), 2)
                    .await
                    .unwrap();
                assert_eq!(page.entries.len(), 0);
                assert!(page.examined <= 2 && page.backend_requests <= 4);
                examined += page.examined;
                cursor = page.next_cursor;
                if cursor.is_none() {
                    break;
                }
            }
            assert!(cursor.is_none());
            assert_eq!(examined, 7);
            assert_eq!(rows(&store, index).await.len(), 1);
            store.replace_due(index, key, None).await.unwrap();
            // Simulate a stale legacy row left by an interrupted old migration.
            legacy(&store, index, key, 1).await;
            let reader = DynamoStateStore {
                client: store.client.clone(),
                table_name: store.table_name.clone(),
                prefix: store.prefix.clone(),
            };
            assert_eq!(reader.all_due(index, i64::MAX).await.unwrap().len(), 0);
            assert_eq!(rows(&reader, index).await.len(), 0);
            assert!(string(&pointer(&reader, index, key).await, "target").is_none());
        }
    }

    #[tokio::test]
    async fn competing_writers_leave_exactly_one_recoverable_hint() {
        let store = std::sync::Arc::new(store().await);
        for index in [DueIndex::Timeout, DueIndex::ChainReady] {
            let key = "ns:tenant:state:contended";
            let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(8));
            let mut tasks = tokio::task::JoinSet::new();
            for deadline in 0..8 {
                let store = store.clone();
                let barrier = barrier.clone();
                tasks.spawn(async move {
                    barrier.wait().await;
                    store.replace_due(index, key, Some(deadline)).await
                });
            }
            let mut successes = 0;
            while let Some(result) = tasks.join_next().await {
                match result.unwrap() {
                    Ok(()) => successes += 1,
                    Err(error) => assert!(error.to_string().contains("contention"), "{error}"),
                }
            }
            assert!(successes > 0);
            assert_eq!(rows(&store, index).await.len(), 1);
            let page = store
                .scan_due_page_bounded(index, 10, None, 3)
                .await
                .unwrap();
            assert_eq!(page.entries.len(), 1);
            assert_eq!(page.entries[0].0, key);
            assert_eq!(page.backend_requests, 2);
        }
    }

    #[tokio::test]
    async fn due_pointer_reads_split_at_the_native_batch_limit() {
        let store = store().await;
        for number in 0..105 {
            store
                .replace_due(
                    DueIndex::Timeout,
                    &format!("ns:tenant:state:batch-{number:03}"),
                    Some(1000),
                )
                .await
                .unwrap();
        }
        let page = store
            .scan_due_page_bounded(DueIndex::Timeout, 1000, None, 105)
            .await
            .unwrap();
        assert_eq!(page.entries.len(), 105);
        assert_eq!(page.examined, 105);
        assert_eq!(
            page.backend_requests, 3,
            "one Query plus two pointer batches"
        );
    }

    #[tokio::test]
    async fn malformed_pointer_does_not_authorize_hint_cleanup() {
        let store = store().await;
        let index = DueIndex::Timeout;
        let key = "ns:tenant:state:malformed";
        let healthy = "ns:tenant:state:healthy";
        store.replace_due(index, key, Some(1000)).await.unwrap();
        store.replace_due(index, healthy, Some(1000)).await.unwrap();
        let valid = pointer(&store, index, key).await;
        let mut invalid = valid.clone();
        invalid.remove("generation");
        store
            .client
            .put_item()
            .table_name(&store.table_name)
            .set_item(Some(invalid))
            .send()
            .await
            .unwrap();
        assert_eq!(store.all_due(index, 1000).await.unwrap(), [healthy]);
        assert_eq!(rows(&store, index).await.len(), 2);
        store
            .client
            .put_item()
            .table_name(&store.table_name)
            .set_item(Some(valid))
            .send()
            .await
            .unwrap();
        assert_eq!(store.all_due(index, 1000).await.unwrap(), [healthy, key]);
    }
}
