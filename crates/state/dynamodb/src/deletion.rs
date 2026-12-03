//! Bounded transactional deletion receipt with up to two guard rows; no table or index traversal.

use std::collections::HashMap;

use acteon_state::{DeleteWithReceipt, ObservedValue, StateError, StateKey};
use aws_sdk_dynamodb::types::{AttributeValue, ConditionCheck, Delete, Put, TransactWriteItem};

use super::{DynamoStateStore, build_pk, build_sk};

fn key(store: &DynamoStateStore, key: &StateKey) -> HashMap<String, AttributeValue> {
    HashMap::from([
        ("pk".into(), AttributeValue::S(build_pk(&store.prefix, key))),
        ("sk".into(), AttributeValue::S(build_sk(key))),
    ])
}

impl DynamoStateStore {
    async fn observed_attribute(
        &self,
        row: ObservedValue<'_>,
    ) -> Result<Option<AttributeValue>, StateError> {
        let snapshot = self
            .client
            .get_item()
            .table_name(&self.table_name)
            .set_key(Some(key(self, row.key)))
            .consistent_read(true)
            .send()
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;
        Ok(match snapshot.item().and_then(|item| item.get("value")) {
            Some(value @ (AttributeValue::S(raw) | AttributeValue::N(raw))) if raw == row.value => {
                Some(value.clone())
            }
            _ => None,
        })
    }

    fn observed_check(
        &self,
        row: ObservedValue<'_>,
        value: AttributeValue,
        now: &str,
    ) -> Result<ConditionCheck, StateError> {
        ConditionCheck::builder()
            .table_name(&self.table_name)
            .set_key(Some(key(self, row.key)))
            .condition_expression("version = :version AND #value = :value AND (attribute_not_exists(expires_at) OR expires_at > :now)")
            .expression_attribute_names("#value", "value")
            .expression_attribute_values(":version", AttributeValue::N(row.version.to_string()))
            .expression_attribute_values(":value", value)
            .expression_attribute_values(":now", AttributeValue::N(now.into()))
            .build()
            .map_err(|e| StateError::Backend(e.to_string()))
    }

    pub(super) async fn commit_deletion_receipt(
        &self,
        request: DeleteWithReceipt<'_>,
    ) -> Result<bool, StateError> {
        request.validate()?;
        let Some(target_value) = self.observed_attribute(request.target).await? else {
            return Ok(false);
        };
        let Some(guard_value) = self.observed_attribute(request.guard).await? else {
            return Ok(false);
        };
        let fence_value = if let Some(row) = request.fence {
            let Some(value) = self.observed_attribute(row).await? else {
                return Ok(false);
            };
            Some((row, value))
        } else {
            None
        };
        // Sample the TTL cutoff after the consistent reads, immediately before
        // constructing the transaction that checks every observed row.
        let now = Self::now_epoch().to_string();
        let condition = "version = :version AND #value = :value AND (attribute_not_exists(expires_at) OR expires_at > :now)";
        let delete = Delete::builder()
            .table_name(&self.table_name)
            .set_key(Some(key(self, request.target.key)))
            .condition_expression(condition)
            .expression_attribute_names("#value", "value")
            .expression_attribute_values(
                ":version",
                AttributeValue::N(request.target.version.to_string()),
            )
            .expression_attribute_values(":value", target_value)
            .expression_attribute_values(":now", AttributeValue::N(now.clone()))
            .build()
            .map_err(|e| StateError::Backend(e.to_string()))?;
        let guard = self.observed_check(request.guard, guard_value, &now)?;
        let fence = fence_value
            .map(|(row, value)| self.observed_check(row, value, &now))
            .transpose()?;
        let mut receipt = key(self, request.receipt_key);
        receipt.insert(
            "value".into(),
            AttributeValue::S(request.receipt_value.into()),
        );
        receipt.insert("version".into(), AttributeValue::N("1".into()));
        let put = Put::builder()
            .table_name(&self.table_name)
            .set_item(Some(receipt))
            .condition_expression("attribute_not_exists(pk) OR expires_at <= :now")
            .expression_attribute_values(":now", AttributeValue::N(now))
            .build()
            .map_err(|e| StateError::Backend(e.to_string()))?;
        let mut transaction = self
            .client
            .transact_write_items()
            .transact_items(TransactWriteItem::builder().delete(delete).build())
            .transact_items(TransactWriteItem::builder().condition_check(guard).build())
            .transact_items(TransactWriteItem::builder().put(put).build());
        if let Some(fence) = fence {
            transaction = transaction
                .transact_items(TransactWriteItem::builder().condition_check(fence).build());
        }
        let result = transaction.send().await;
        match result {
            Ok(_) => Ok(true),
            Err(error) => {
                let error = error.into_service_error();
                if let aws_sdk_dynamodb::operation::transact_write_items::TransactWriteItemsError::TransactionCanceledException(cancelled) = &error {
                    let reasons = cancelled.cancellation_reasons();
                    if reasons.iter().any(|reason| reason.code() == Some("ConditionalCheckFailed"))
                        && reasons.iter().all(|reason| matches!(reason.code(), None | Some("None" | "ConditionalCheckFailed"))) {
                        return Ok(false);
                    }
                }
                Err(StateError::Backend(error.to_string()))
            }
        }
    }
}
