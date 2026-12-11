use aws_sdk_dynamodb::Client;
use aws_sdk_dynamodb::types::{
    AttributeDefinition, BillingMode, GlobalSecondaryIndex, KeySchemaElement, KeyType, Projection,
    ProjectionType, ScalarAttributeType, TimeToLiveSpecification,
};

fn attr_def(name: &str, attr_type: ScalarAttributeType) -> AttributeDefinition {
    AttributeDefinition::builder()
        .attribute_name(name)
        .attribute_type(attr_type)
        .build()
        .expect("valid attribute definition")
}

fn gsi_all(index_name: &str, pk: &str, sk: &str) -> GlobalSecondaryIndex {
    GlobalSecondaryIndex::builder()
        .index_name(index_name)
        .key_schema(
            KeySchemaElement::builder()
                .attribute_name(pk)
                .key_type(KeyType::Hash)
                .build()
                .expect("valid key schema"),
        )
        .key_schema(
            KeySchemaElement::builder()
                .attribute_name(sk)
                .key_type(KeyType::Range)
                .build()
                .expect("valid key schema"),
        )
        .projection(
            Projection::builder()
                .projection_type(ProjectionType::All)
                .build(),
        )
        .build()
        .expect("valid GSI")
}

/// Create the `DynamoDB` audit table programmatically.
///
/// The table uses a single partition key `id` (String) with three Global
/// Secondary Indexes for efficient query patterns:
///
/// - **`ns_tenant_dispatched`** — PK: `ns_tenant`, SK: `dispatched_at_ms`
/// - **`ns_tenant_sequence`** — PK: `ns_tenant`, SK: `sequence_number`
/// - **`action_id_index`** — PK: `action_id`, SK: `dispatched_at_ms`
///
/// Uses `PAY_PER_REQUEST` billing mode and enables native TTL on `expires_at_ttl`.
///
/// This is intended for tests and local development. In production you would
/// typically provision the table via Infrastructure-as-Code tooling.
///
/// # Errors
///
/// Returns an error if the `CreateTable` call fails for reasons other than
/// the table already existing.
#[allow(
    clippy::result_large_err,
    reason = "preserve the public AWS SDK error type for this provisioning helper"
)]
pub async fn create_audit_table(
    client: &Client,
    table_name: &str,
) -> Result<(), aws_sdk_dynamodb::Error> {
    let result = client
        .create_table()
        .table_name(table_name)
        .key_schema(
            KeySchemaElement::builder()
                .attribute_name("id")
                .key_type(KeyType::Hash)
                .build()
                .expect("valid key schema"),
        )
        .attribute_definitions(attr_def("id", ScalarAttributeType::S))
        .attribute_definitions(attr_def("ns_tenant", ScalarAttributeType::S))
        .attribute_definitions(attr_def("dispatched_at_ms", ScalarAttributeType::N))
        .attribute_definitions(attr_def("sequence_number", ScalarAttributeType::N))
        .attribute_definitions(attr_def("action_id", ScalarAttributeType::S))
        .global_secondary_indexes(gsi_all(
            "ns_tenant_dispatched",
            "ns_tenant",
            "dispatched_at_ms",
        ))
        .global_secondary_indexes(gsi_all(
            "ns_tenant_sequence",
            "ns_tenant",
            "sequence_number",
        ))
        .global_secondary_indexes(gsi_all("action_id_index", "action_id", "dispatched_at_ms"))
        .billing_mode(BillingMode::PayPerRequest)
        .send()
        .await;

    match result {
        Ok(_) => {}
        Err(err) => {
            let service_err = err.into_service_error();
            if !service_err.is_resource_in_use_exception() {
                return Err(service_err.into());
            }
        }
    }

    // Enable TTL on expires_at_ttl attribute.
    let ttl_result = client
        .update_time_to_live()
        .table_name(table_name)
        .time_to_live_specification(
            TimeToLiveSpecification::builder()
                .enabled(true)
                .attribute_name("expires_at_ttl")
                .build()
                .expect("valid TTL spec"),
        )
        .send()
        .await;

    // Tolerate "TTL already enabled" errors.
    if let Err(err) = ttl_result {
        let msg = err.to_string();
        if !msg.contains("already enabled") && !msg.contains("TimeToLive is already enabled") {
            tracing::warn!(error = %msg, "failed to enable TTL on audit table (non-fatal)");
        }
    }

    Ok(())
}
