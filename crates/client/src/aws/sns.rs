//! Helpers for creating SNS actions.
use acteon_core::ActionRequest;

/// Create a builder for an SNS publish action.
pub fn publish() -> SnsPublishBuilder {
    SnsPublishBuilder {
        message: String::new(),
        subject: None,
        topic_arn: None,
        message_group_id: None,
        message_dedup_id: None,
        dedup_key: None,
    }
}

/// Builder for an SNS publish action.
#[derive(Debug)]
pub struct SnsPublishBuilder {
    message: String,
    subject: Option<String>,
    topic_arn: Option<String>,
    message_group_id: Option<String>,
    message_dedup_id: Option<String>,
    dedup_key: Option<String>,
}

impl SnsPublishBuilder {
    /// Set the message body.
    #[must_use]
    pub fn message(mut self, message: impl Into<String>) -> Self {
        self.message = message.into();
        self
    }

    /// Set the message subject (for email-protocol subscriptions).
    #[must_use]
    pub fn subject(mut self, subject: impl Into<String>) -> Self {
        self.subject = Some(subject.into());
        self
    }

    /// Override the topic ARN configured on the provider.
    #[must_use]
    pub fn topic_arn(mut self, arn: impl Into<String>) -> Self {
        self.topic_arn = Some(arn.into());
        self
    }

    /// Set the message group ID (for FIFO topics).
    #[must_use]
    pub fn message_group_id(mut self, id: impl Into<String>) -> Self {
        self.message_group_id = Some(id.into());
        self
    }

    /// Set the message deduplication ID (for FIFO topics).
    #[must_use]
    pub fn message_dedup_id(mut self, id: impl Into<String>) -> Self {
        self.message_dedup_id = Some(id.into());
        self
    }

    /// Set a deduplication key on the `ActionRequest`.
    #[must_use]
    pub fn dedup_key(mut self, key: impl Into<String>) -> Self {
        self.dedup_key = Some(key.into());
        self
    }

    /// Build the SNS publish `ActionRequest`.
    ///
    /// # Panics
    ///
    /// Panics if `message` has not been set.
    pub fn build(self) -> ActionRequest {
        assert!(!self.message.is_empty(), "SNS message must be set");

        let mut payload = serde_json::Map::new();
        payload.insert(
            "message".to_string(),
            serde_json::Value::String(self.message),
        );

        if let Some(v) = self.subject {
            payload.insert("subject".to_string(), serde_json::Value::String(v));
        }
        if let Some(v) = self.topic_arn {
            payload.insert("topic_arn".to_string(), serde_json::Value::String(v));
        }
        if let Some(v) = self.message_group_id {
            payload.insert("message_group_id".to_string(), serde_json::Value::String(v));
        }
        if let Some(v) = self.message_dedup_id {
            payload.insert("message_dedup_id".to_string(), serde_json::Value::String(v));
        }

        let mut action =
            ActionRequest::new("aws-sns", "publish", serde_json::Value::Object(payload));

        if let Some(key) = self.dedup_key {
            action.dedup_key = Some(key);
        }

        action
    }
}
