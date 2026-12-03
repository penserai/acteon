use acteon_bus::{SchemaValidator, SchemaValidatorError, ValidationIssue};
use acteon_core::{Schema, Topic};
use acteon_state::{KeyKind, StateKey, StateStore};

#[derive(Debug, thiserror::Error)]
pub(crate) enum DeliveryValidationError {
    #[error(transparent)]
    State(#[from] acteon_state::StateError),
    #[error(transparent)]
    Decode(#[from] serde_json::Error),
    #[error("{0}")]
    Configuration(String),
    #[error("payload does not match schema '{subject}' v{version}")]
    InvalidPayload {
        subject: String,
        version: i32,
        issues: Vec<ValidationIssue>,
    },
}

/// Resolve the current durable topic binding on every delivery attempt.
pub(crate) async fn validate_payload(
    store: &dyn StateStore,
    namespace: &str,
    tenant: &str,
    kafka_topic: &str,
    payload: &serde_json::Value,
) -> Result<(), DeliveryValidationError> {
    let topic_key = StateKey::new(namespace, tenant, KeyKind::BusTopic, kafka_topic);
    let raw = store.get(&topic_key).await?.ok_or_else(|| {
        DeliveryValidationError::Configuration(format!("topic '{kafka_topic}' is not registered"))
    })?;
    let topic: Topic = serde_json::from_str(&raw)?;
    if topic.namespace != namespace
        || topic.tenant != tenant
        || topic.kafka_topic_name() != kafka_topic
    {
        return Err(DeliveryValidationError::Configuration(
            "topic identity does not match its storage key".into(),
        ));
    }
    let (subject, version) = match (&topic.schema_subject, topic.schema_version) {
        (None, None) => return Ok(()),
        (Some(subject), Some(version)) => (subject, version),
        _ => {
            return Err(DeliveryValidationError::Configuration(
                "incomplete topic schema binding".into(),
            ));
        }
    };
    let schema_key = StateKey::new(
        namespace,
        tenant,
        KeyKind::BusSchema,
        format!("{subject}:{version}"),
    );
    let raw = store.get(&schema_key).await?.ok_or_else(|| {
        DeliveryValidationError::Configuration(format!(
            "topic binding points at missing schema '{subject}' v{version}"
        ))
    })?;
    let schema: Schema = serde_json::from_str(&raw)?;
    if schema.namespace != namespace
        || schema.tenant != tenant
        || schema.subject != *subject
        || schema.version != version
    {
        return Err(DeliveryValidationError::Configuration(
            "schema identity does not match its storage key".into(),
        ));
    }
    let validator = SchemaValidator::new();
    validator
        .register(namespace, tenant, subject, version, &schema.body)
        .map_err(|error| DeliveryValidationError::Configuration(error.to_string()))?;
    validator
        .validate(namespace, tenant, subject, version, payload)
        .map_err(|error| match error {
            SchemaValidatorError::InvalidPayload(issues) => {
                DeliveryValidationError::InvalidPayload {
                    subject: subject.clone(),
                    version,
                    issues,
                }
            }
            other => DeliveryValidationError::Configuration(other.to_string()),
        })
}
