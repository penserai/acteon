//! Helpers for creating S3 actions.
use acteon_core::ActionRequest;
use std::collections::HashMap;

/// Create a builder for an S3 put-object action.
pub fn put_object() -> S3PutObjectBuilder {
    S3PutObjectBuilder {
        bucket: None,
        key: String::new(),
        body: None,
        body_base64: None,
        content_type: None,
        metadata: None,
        dedup_key: None,
    }
}

/// Create a builder for an S3 get-object action.
pub fn get_object() -> S3GetObjectBuilder {
    S3GetObjectBuilder {
        bucket: None,
        key: String::new(),
        dedup_key: None,
    }
}

/// Create a builder for an S3 delete-object action.
pub fn delete_object() -> S3DeleteObjectBuilder {
    S3DeleteObjectBuilder {
        bucket: None,
        key: String::new(),
        dedup_key: None,
    }
}

/// Builder for an S3 put-object action.
#[derive(Debug)]
pub struct S3PutObjectBuilder {
    bucket: Option<String>,
    key: String,
    body: Option<String>,
    body_base64: Option<String>,
    content_type: Option<String>,
    metadata: Option<HashMap<String, String>>,
    dedup_key: Option<String>,
}

impl S3PutObjectBuilder {
    /// Override the bucket name configured on the provider.
    #[must_use]
    pub fn bucket(mut self, bucket: impl Into<String>) -> Self {
        self.bucket = Some(bucket.into());
        self
    }

    /// Set the object key.
    #[must_use]
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = key.into();
        self
    }

    /// Set the object body as a UTF-8 string.
    #[must_use]
    pub fn body(mut self, body: impl Into<String>) -> Self {
        self.body = Some(body.into());
        self
    }

    /// Set the object body as base64-encoded bytes.
    #[must_use]
    pub fn body_base64(mut self, data: impl Into<String>) -> Self {
        self.body_base64 = Some(data.into());
        self
    }

    /// Set the content type (e.g., `"application/json"`).
    #[must_use]
    pub fn content_type(mut self, ct: impl Into<String>) -> Self {
        self.content_type = Some(ct.into());
        self
    }

    /// Set object metadata as key-value string pairs.
    #[must_use]
    pub fn metadata(mut self, metadata: HashMap<String, String>) -> Self {
        self.metadata = Some(metadata);
        self
    }

    /// Set a deduplication key on the `ActionRequest`.
    #[must_use]
    pub fn dedup_key(mut self, key: impl Into<String>) -> Self {
        self.dedup_key = Some(key.into());
        self
    }

    /// Build the S3 put-object `ActionRequest`.
    ///
    /// # Panics
    ///
    /// Panics if `key` has not been set.
    pub fn build(self) -> ActionRequest {
        assert!(!self.key.is_empty(), "S3 object key must be set");

        let mut payload = serde_json::Map::new();
        payload.insert("key".to_string(), serde_json::Value::String(self.key));

        if let Some(v) = self.bucket {
            payload.insert("bucket".to_string(), serde_json::Value::String(v));
        }
        if let Some(v) = self.body {
            payload.insert("body".to_string(), serde_json::Value::String(v));
        }
        if let Some(v) = self.body_base64 {
            payload.insert("body_base64".to_string(), serde_json::Value::String(v));
        }
        if let Some(v) = self.content_type {
            payload.insert("content_type".to_string(), serde_json::Value::String(v));
        }
        if let Some(v) = self.metadata {
            payload.insert(
                "metadata".to_string(),
                serde_json::to_value(v).expect("HashMap<String, String> serialization cannot fail"),
            );
        }

        let mut action =
            ActionRequest::new("aws-s3", "put_object", serde_json::Value::Object(payload));

        if let Some(key) = self.dedup_key {
            action.dedup_key = Some(key);
        }

        action
    }
}

/// Builder for an S3 get-object action.
#[derive(Debug)]
pub struct S3GetObjectBuilder {
    bucket: Option<String>,
    key: String,
    dedup_key: Option<String>,
}

impl S3GetObjectBuilder {
    /// Override the bucket name configured on the provider.
    #[must_use]
    pub fn bucket(mut self, bucket: impl Into<String>) -> Self {
        self.bucket = Some(bucket.into());
        self
    }

    /// Set the object key.
    #[must_use]
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = key.into();
        self
    }

    /// Set a deduplication key on the `ActionRequest`.
    #[must_use]
    pub fn dedup_key(mut self, key: impl Into<String>) -> Self {
        self.dedup_key = Some(key.into());
        self
    }

    /// Build the S3 get-object `ActionRequest`.
    ///
    /// # Panics
    ///
    /// Panics if `key` has not been set.
    pub fn build(self) -> ActionRequest {
        assert!(!self.key.is_empty(), "S3 object key must be set");

        let mut payload = serde_json::Map::new();
        payload.insert("key".to_string(), serde_json::Value::String(self.key));

        if let Some(v) = self.bucket {
            payload.insert("bucket".to_string(), serde_json::Value::String(v));
        }

        let mut action =
            ActionRequest::new("aws-s3", "get_object", serde_json::Value::Object(payload));

        if let Some(key) = self.dedup_key {
            action.dedup_key = Some(key);
        }

        action
    }
}

/// Builder for an S3 delete-object action.
#[derive(Debug)]
pub struct S3DeleteObjectBuilder {
    bucket: Option<String>,
    key: String,
    dedup_key: Option<String>,
}

impl S3DeleteObjectBuilder {
    /// Override the bucket name configured on the provider.
    #[must_use]
    pub fn bucket(mut self, bucket: impl Into<String>) -> Self {
        self.bucket = Some(bucket.into());
        self
    }

    /// Set the object key.
    #[must_use]
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = key.into();
        self
    }

    /// Set a deduplication key on the `ActionRequest`.
    #[must_use]
    pub fn dedup_key(mut self, key: impl Into<String>) -> Self {
        self.dedup_key = Some(key.into());
        self
    }

    /// Build the S3 delete-object `ActionRequest`.
    ///
    /// # Panics
    ///
    /// Panics if `key` has not been set.
    pub fn build(self) -> ActionRequest {
        assert!(!self.key.is_empty(), "S3 object key must be set");

        let mut payload = serde_json::Map::new();
        payload.insert("key".to_string(), serde_json::Value::String(self.key));

        if let Some(v) = self.bucket {
            payload.insert("bucket".to_string(), serde_json::Value::String(v));
        }

        let mut action = ActionRequest::new(
            "aws-s3",
            "delete_object",
            serde_json::Value::Object(payload),
        );

        if let Some(key) = self.dedup_key {
            action.dedup_key = Some(key);
        }

        action
    }
}
