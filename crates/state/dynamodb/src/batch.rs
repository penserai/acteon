use std::collections::HashMap;

use acteon_state::{BatchChange, BatchCondition, ConditionalMutation, ObservedValue, StateError};
use aws_sdk_dynamodb::operation::transact_write_items::TransactWriteItemsError;
use aws_sdk_dynamodb::types::{AttributeValue, ConditionCheck, Delete, Put, TransactWriteItem};

use super::{DynamoStateStore, build_pk, build_sk};

pub(super) fn transaction_error(error: &TransactWriteItemsError) -> Result<bool, StateError> {
    if let TransactWriteItemsError::TransactionCanceledException(cancelled) = error {
        let reasons = cancelled.cancellation_reasons();
        if reasons
            .iter()
            .any(|reason| reason.code() == Some("ConditionalCheckFailed"))
            && reasons.iter().all(|reason| {
                matches!(
                    reason.code(),
                    None | Some("None" | "ConditionalCheckFailed")
                )
            })
        {
            return Ok(false);
        }
    }
    Err(StateError::Backend(error.to_string()))
}

impl DynamoStateStore {
    pub(super) async fn commit_batch(
        &self,
        batch: &[ConditionalMutation<'_>],
    ) -> Result<bool, StateError> {
        acteon_state::batch::validate_batch(batch)?;
        // Legacy counters may store value as N instead of S. Observe its exact
        // type consistently and fence the final transaction with value/version.
        let mut observed = Vec::with_capacity(batch.len());
        for mutation in batch {
            observed.push(match mutation.condition {
                BatchCondition::Absent => None,
                BatchCondition::Matches { version, value } => {
                    let Some(value) = self
                        .observed_attribute(ObservedValue {
                            key: mutation.key,
                            version,
                            value,
                        })
                        .await?
                    else {
                        return Ok(false);
                    };
                    Some(value)
                }
            });
        }
        let now = Self::now_epoch().to_string();
        let mut transaction = self.client.transact_write_items();
        for (mutation, observed) in batch.iter().zip(observed) {
            let key = HashMap::from([
                (
                    "pk".to_owned(),
                    AttributeValue::S(build_pk(&self.prefix, mutation.key)),
                ),
                ("sk".to_owned(), AttributeValue::S(build_sk(mutation.key))),
            ]);
            let mut values = HashMap::from([(":now".to_owned(), AttributeValue::N(now.clone()))]);
            let (condition, names, version) = match mutation.condition {
                BatchCondition::Absent => {
                    ("attribute_not_exists(pk) OR expires_at <= :now", None, 0)
                }
                BatchCondition::Matches { version, .. } => {
                    values.insert(":version".into(), AttributeValue::N(version.to_string()));
                    values.insert(":value".into(), observed.expect("observed value"));
                    (
                        "version = :version AND #value = :value AND (attribute_not_exists(expires_at) OR expires_at > :now)",
                        Some(HashMap::from([("#value".to_owned(), "value".to_owned())])),
                        version,
                    )
                }
            };
            let item = match mutation.change {
                BatchChange::Keep => TransactWriteItem::builder()
                    .condition_check(
                        ConditionCheck::builder()
                            .table_name(&self.table_name)
                            .set_key(Some(key))
                            .condition_expression(condition)
                            .set_expression_attribute_names(names)
                            .set_expression_attribute_values(Some(values))
                            .build()
                            .map_err(|e| StateError::Backend(e.to_string()))?,
                    )
                    .build(),
                BatchChange::Delete => TransactWriteItem::builder()
                    .delete(
                        Delete::builder()
                            .table_name(&self.table_name)
                            .set_key(Some(key))
                            .condition_expression(condition)
                            .set_expression_attribute_names(names)
                            .set_expression_attribute_values(Some(values))
                            .build()
                            .map_err(|e| StateError::Backend(e.to_string()))?,
                    )
                    .build(),
                BatchChange::Put(value) => {
                    let mut item = key;
                    item.insert("value".into(), AttributeValue::S(value.into()));
                    item.insert(
                        "version".into(),
                        AttributeValue::N((version + 1).to_string()),
                    );
                    TransactWriteItem::builder()
                        .put(
                            Put::builder()
                                .table_name(&self.table_name)
                                .set_item(Some(item))
                                .condition_expression(condition)
                                .set_expression_attribute_names(names)
                                .set_expression_attribute_values(Some(values))
                                .build()
                                .map_err(|e| StateError::Backend(e.to_string()))?,
                        )
                        .build()
                }
            };
            transaction = transaction.transact_items(item);
        }
        match transaction.send().await {
            Ok(_) => Ok(true),
            Err(error) => transaction_error(&error.into_service_error()),
        }
    }
}
