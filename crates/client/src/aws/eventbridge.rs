//! Helpers for creating `EventBridge` actions.
use acteon_core::ActionRequest;

/// Create a builder for an `EventBridge` put-event action.
pub fn put_event() -> EventBridgePutBuilder {
    EventBridgePutBuilder {
        source: String::new(),
        detail_type: String::new(),
        detail: serde_json::Value::Object(serde_json::Map::new()),
        event_bus_name: None,
        resources: None,
        dedup_key: None,
    }
}

/// Builder for an `EventBridge` put-event action.
#[derive(Debug)]
pub struct EventBridgePutBuilder {
    source: String,
    detail_type: String,
    detail: serde_json::Value,
    event_bus_name: Option<String>,
    resources: Option<Vec<String>>,
    dedup_key: Option<String>,
}

impl EventBridgePutBuilder {
    /// Set the event source (e.g., `"com.myapp.orders"`).
    #[must_use]
    pub fn source(mut self, source: impl Into<String>) -> Self {
        self.source = source.into();
        self
    }

    /// Set the detail type (e.g., `"OrderCreated"`).
    #[must_use]
    pub fn detail_type(mut self, detail_type: impl Into<String>) -> Self {
        self.detail_type = detail_type.into();
        self
    }

    /// Set the event detail as a JSON value.
    #[must_use]
    pub fn detail(mut self, detail: serde_json::Value) -> Self {
        self.detail = detail;
        self
    }

    /// Override the event bus name configured on the provider.
    #[must_use]
    pub fn event_bus_name(mut self, name: impl Into<String>) -> Self {
        self.event_bus_name = Some(name.into());
        self
    }

    /// Set the list of resource ARNs associated with this event.
    #[must_use]
    pub fn resources(mut self, resources: Vec<String>) -> Self {
        self.resources = Some(resources);
        self
    }

    /// Set a deduplication key on the `ActionRequest`.
    #[must_use]
    pub fn dedup_key(mut self, key: impl Into<String>) -> Self {
        self.dedup_key = Some(key.into());
        self
    }

    /// Build the `EventBridge` put-event `ActionRequest`.
    ///
    /// # Panics
    ///
    /// Panics if `source` or `detail_type` have not been set.
    pub fn build(self) -> ActionRequest {
        assert!(!self.source.is_empty(), "EventBridge source must be set");
        assert!(
            !self.detail_type.is_empty(),
            "EventBridge detail_type must be set"
        );

        let mut payload = serde_json::Map::new();
        payload.insert("source".to_string(), serde_json::Value::String(self.source));
        payload.insert(
            "detail_type".to_string(),
            serde_json::Value::String(self.detail_type),
        );
        payload.insert("detail".to_string(), self.detail);

        if let Some(v) = self.event_bus_name {
            payload.insert("event_bus_name".to_string(), serde_json::Value::String(v));
        }
        if let Some(v) = self.resources {
            payload.insert(
                "resources".to_string(),
                serde_json::to_value(v).expect("Vec<String> serialization cannot fail"),
            );
        }

        let mut action = ActionRequest::new(
            "aws-eventbridge",
            "put_event",
            serde_json::Value::Object(payload),
        );

        if let Some(key) = self.dedup_key {
            action.dedup_key = Some(key);
        }

        action
    }
}
