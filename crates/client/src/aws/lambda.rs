//! Helpers for creating Lambda actions.
use acteon_core::ActionRequest;

/// Create a builder for a Lambda invoke action.
pub fn invoke() -> LambdaInvokeBuilder {
    LambdaInvokeBuilder {
        function_name: None,
        payload: serde_json::Value::Object(serde_json::Map::new()),
        invocation_type: None,
        dedup_key: None,
    }
}

/// Builder for a Lambda invoke action.
#[derive(Debug)]
pub struct LambdaInvokeBuilder {
    function_name: Option<String>,
    payload: serde_json::Value,
    invocation_type: Option<String>,
    dedup_key: Option<String>,
}

impl LambdaInvokeBuilder {
    /// Override the function name configured on the provider.
    #[must_use]
    pub fn function_name(mut self, name: impl Into<String>) -> Self {
        self.function_name = Some(name.into());
        self
    }

    /// Set the JSON payload to pass to the Lambda function.
    #[must_use]
    pub fn payload(mut self, payload: serde_json::Value) -> Self {
        self.payload = payload;
        self
    }

    /// Set the invocation type: `"RequestResponse"`, `"Event"`, or `"DryRun"`.
    #[must_use]
    pub fn invocation_type(mut self, typ: impl Into<String>) -> Self {
        self.invocation_type = Some(typ.into());
        self
    }

    /// Set a deduplication key on the `ActionRequest`.
    #[must_use]
    pub fn dedup_key(mut self, key: impl Into<String>) -> Self {
        self.dedup_key = Some(key.into());
        self
    }

    /// Build the Lambda invoke `ActionRequest`.
    pub fn build(self) -> ActionRequest {
        let mut payload = serde_json::Map::new();
        payload.insert("payload".to_string(), self.payload);

        if let Some(v) = self.function_name {
            payload.insert("function_name".to_string(), serde_json::Value::String(v));
        }
        if let Some(v) = self.invocation_type {
            payload.insert("invocation_type".to_string(), serde_json::Value::String(v));
        }

        let mut action =
            ActionRequest::new("aws-lambda", "invoke", serde_json::Value::Object(payload));

        if let Some(key) = self.dedup_key {
            action.dedup_key = Some(key);
        }

        action
    }
}
