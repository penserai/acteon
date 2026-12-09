//! Helpers for creating SQS actions.
use acteon_core::ActionRequest;
use std::collections::HashMap;

/// Create a builder for an SQS send-message action.
pub fn send_message() -> SqsSendBuilder {
    SqsSendBuilder {
        message_body: String::new(),
        queue_url: None,
        delay_seconds: None,
        message_group_id: None,
        message_dedup_id: None,
        message_attributes: None,
        dedup_key: None,
    }
}

/// Builder for an SQS send-message action.
#[derive(Debug)]
pub struct SqsSendBuilder {
    message_body: String,
    queue_url: Option<String>,
    delay_seconds: Option<u32>,
    message_group_id: Option<String>,
    message_dedup_id: Option<String>,
    message_attributes: Option<HashMap<String, String>>,
    dedup_key: Option<String>,
}

impl SqsSendBuilder {
    /// Set the message body.
    #[must_use]
    pub fn message_body(mut self, body: impl Into<String>) -> Self {
        self.message_body = body.into();
        self
    }

    /// Override the queue URL configured on the provider.
    #[must_use]
    pub fn queue_url(mut self, url: impl Into<String>) -> Self {
        self.queue_url = Some(url.into());
        self
    }

    /// Set the message delivery delay in seconds (0-900).
    #[must_use]
    pub fn delay_seconds(mut self, seconds: u32) -> Self {
        self.delay_seconds = Some(seconds);
        self
    }

    /// Set the message group ID (for FIFO queues).
    #[must_use]
    pub fn message_group_id(mut self, id: impl Into<String>) -> Self {
        self.message_group_id = Some(id.into());
        self
    }

    /// Set the message deduplication ID (for FIFO queues).
    #[must_use]
    pub fn message_dedup_id(mut self, id: impl Into<String>) -> Self {
        self.message_dedup_id = Some(id.into());
        self
    }

    /// Set message attributes as key-value string pairs.
    #[must_use]
    pub fn message_attributes(mut self, attrs: HashMap<String, String>) -> Self {
        self.message_attributes = Some(attrs);
        self
    }

    /// Set a deduplication key on the `ActionRequest`.
    #[must_use]
    pub fn dedup_key(mut self, key: impl Into<String>) -> Self {
        self.dedup_key = Some(key.into());
        self
    }

    /// Build the SQS send-message `ActionRequest`.
    ///
    /// # Panics
    ///
    /// Panics if `message_body` has not been set.
    pub fn build(self) -> ActionRequest {
        assert!(
            !self.message_body.is_empty(),
            "SQS message_body must be set"
        );

        let mut payload = serde_json::Map::new();
        payload.insert(
            "message_body".to_string(),
            serde_json::Value::String(self.message_body),
        );

        if let Some(v) = self.queue_url {
            payload.insert("queue_url".to_string(), serde_json::Value::String(v));
        }
        if let Some(v) = self.delay_seconds {
            payload.insert(
                "delay_seconds".to_string(),
                serde_json::Value::Number(v.into()),
            );
        }
        if let Some(v) = self.message_group_id {
            payload.insert("message_group_id".to_string(), serde_json::Value::String(v));
        }
        if let Some(v) = self.message_dedup_id {
            payload.insert("message_dedup_id".to_string(), serde_json::Value::String(v));
        }
        if let Some(v) = self.message_attributes {
            payload.insert(
                "message_attributes".to_string(),
                serde_json::to_value(v).expect("HashMap<String, String> serialization cannot fail"),
            );
        }

        let mut action = ActionRequest::new(
            "aws-sqs",
            "send_message",
            serde_json::Value::Object(payload),
        );

        if let Some(key) = self.dedup_key {
            action.dedup_key = Some(key);
        }

        action
    }
}
