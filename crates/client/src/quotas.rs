use serde::{Deserialize, Serialize};

use crate::dispatch::ErrorResponse;
use crate::{ActeonClient, Error};

/// Request to create a quota policy.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct CreateQuotaRequest {
    /// Whether this quota is active. Omission defaults to true on the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Optional provider scope. When omitted, the policy is
    /// generic and counts every dispatch for the tenant. When set,
    /// only dispatches to the named provider count against this
    /// policy — useful for stacking a tenant-wide daily cap with
    /// per-provider burst caps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Optional principal (caller) scope. When omitted, the policy
    /// applies to every caller. When set, only dispatches made by
    /// that caller (API key name or JWT subject) count against the
    /// policy — useful for carving out per-API-key budgets on top
    /// of a tenant-wide cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<String>,
    /// Whether this policy applies per-principal.
    #[serde(default)]
    pub per_principal: bool,
    /// Maximum number of actions allowed in the window.
    pub max_actions: u64,
    /// Time window: hourly, daily, weekly, monthly, or seconds as a string.
    pub window: String,
    /// Behavior: `block`, `warn`, `degrade:PROVIDER`, or `notify:TARGET`.
    /// Parameterized behaviors serialize to the server's structured enum.
    #[serde(
        serialize_with = "serialize_behavior",
        deserialize_with = "deserialize_behavior"
    )]
    pub overage_behavior: String,
    /// Optional description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Arbitrary key-value labels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels: Option<std::collections::HashMap<String, String>>,
}

/// Request to update a quota policy.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct UpdateQuotaRequest {
    /// Updated maximum actions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_actions: Option<u64>,
    /// Updated time window.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    /// Updated overage behavior.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(
        default,
        serialize_with = "serialize_optional_behavior",
        deserialize_with = "deserialize_optional_behavior"
    )]
    pub overage_behavior: Option<String>,
    /// Updated description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Whether the quota is enabled.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Whether the quota applies per-principal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub per_principal: Option<bool>,
    /// Replacement label set. `None` leaves existing labels unchanged.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels: Option<std::collections::HashMap<String, String>>,
}

/// A quota policy.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuotaPolicy {
    /// Unique quota policy ID.
    pub id: String,
    /// Namespace.
    pub namespace: String,
    /// Tenant.
    pub tenant: String,
    /// Optional provider scope (`None` = generic catch-all).
    #[serde(default)]
    pub provider: Option<String>,
    /// Optional principal scope (`None` = applies to every caller).
    #[serde(default)]
    pub principal: Option<String>,
    /// Whether this policy applies per-principal.
    pub per_principal: bool,
    /// Maximum number of actions allowed in the window.
    pub max_actions: u64,
    /// Time window: hourly, daily, weekly, monthly, or seconds as a string.
    #[serde(
        serialize_with = "serialize_window",
        deserialize_with = "deserialize_window"
    )]
    pub window: String,
    /// Behavior when quota is exceeded.
    #[serde(
        serialize_with = "serialize_behavior",
        deserialize_with = "deserialize_behavior"
    )]
    pub overage_behavior: String,
    /// Whether the quota is currently enabled.
    pub enabled: bool,
    /// When the quota was created.
    pub created_at: String,
    /// When the quota was last updated.
    pub updated_at: String,
    /// Optional description.
    #[serde(default)]
    pub description: Option<String>,
    /// Arbitrary labels.
    #[serde(default)]
    pub labels: Option<std::collections::HashMap<String, String>>,
}

/// Response from listing quota policies.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListQuotasResponse {
    /// List of quota policies.
    pub quotas: Vec<QuotaPolicy>,
    /// Matching rows on this page, not a global total.
    pub count: usize,
    /// Continue even on empty pages; absent/null ends traversal.
    #[serde(default)]
    pub next_cursor: Option<String>,
    /// Candidates examined by this request.
    #[serde(default)]
    pub examined: usize,
    /// Discovery is rebuilding its index.
    #[serde(default)]
    pub index_migration: bool,
}

/// Bounded quota discovery; keep filters, limit and offset unchanged with a cursor.
#[derive(Debug, Default, Clone, Serialize)]
pub struct QuotaQuery {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub principal: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

/// Current usage statistics for a quota.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuotaUsage {
    /// Tenant.
    pub tenant: String,
    /// Namespace.
    pub namespace: String,
    /// Number of actions used in the current window.
    pub used: u64,
    /// The quota limit.
    pub limit: u64,
    /// Remaining actions in the current window.
    pub remaining: u64,
    /// Time window.
    #[serde(
        serialize_with = "serialize_window",
        deserialize_with = "deserialize_window"
    )]
    pub window: String,
    /// When the current window resets (ISO 8601).
    pub resets_at: String,
    /// Overage behavior.
    #[serde(
        serialize_with = "serialize_behavior",
        deserialize_with = "deserialize_behavior"
    )]
    pub overage_behavior: String,
}

// Preserve the native client's existing string fields while representing all
// server enum variants on the wire. The same shorthand is used by CLI flags.
fn behavior_wire(value: &str) -> serde_json::Value {
    match value.split_once(':') {
        Some(("degrade", provider)) => {
            serde_json::json!({"degrade": {"fallback_provider": provider}})
        }
        Some(("notify", target)) => serde_json::json!({"notify": {"target": target}}),
        _ => serde_json::Value::String(value.into()),
    }
}

fn behavior_native(value: serde_json::Value) -> Result<String, serde_json::Error> {
    if let serde_json::Value::String(value) = value {
        return Ok(value);
    }
    let behavior: acteon_core::OverageBehavior = serde_json::from_value(value)?;
    Ok(match behavior {
        acteon_core::OverageBehavior::Block => "block".into(),
        acteon_core::OverageBehavior::Warn => "warn".into(),
        acteon_core::OverageBehavior::Degrade { fallback_provider } => {
            format!("degrade:{fallback_provider}")
        }
        acteon_core::OverageBehavior::Notify { target } => format!("notify:{target}"),
    })
}

fn serialize_behavior<S: serde::Serializer>(value: &str, serializer: S) -> Result<S::Ok, S::Error> {
    behavior_wire(value).serialize(serializer)
}

fn deserialize_behavior<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<String, D::Error> {
    behavior_native(serde_json::Value::deserialize(deserializer)?).map_err(serde::de::Error::custom)
}

#[allow(clippy::ref_option)]
fn serialize_optional_behavior<S: serde::Serializer>(
    value: &Option<String>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    value.as_deref().map(behavior_wire).serialize(serializer)
}

fn deserialize_optional_behavior<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    Option::<serde_json::Value>::deserialize(deserializer)?
        .map(behavior_native)
        .transpose()
        .map_err(serde::de::Error::custom)
}

fn serialize_window<S: serde::Serializer>(value: &str, serializer: S) -> Result<S::Ok, S::Error> {
    match value.parse::<u64>() {
        Ok(seconds) => acteon_core::QuotaWindow::Custom { seconds }.serialize(serializer),
        Err(_) => value.serialize(serializer),
    }
}

fn deserialize_window<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<String, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    if let serde_json::Value::String(value) = value {
        return Ok(value);
    }
    let window: acteon_core::QuotaWindow =
        serde_json::from_value(value).map_err(serde::de::Error::custom)?;
    Ok(match window {
        acteon_core::QuotaWindow::Custom { seconds } => seconds.to_string(),
        other => other.to_string(),
    })
}

impl ActeonClient {
    /// Create a new quota policy.
    pub async fn create_quota(&self, req: &CreateQuotaRequest) -> Result<QuotaPolicy, Error> {
        let url = format!("{}/v1/quotas", self.base_url);

        let response = self
            .add_auth(self.client.post(&url))
            .json(req)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;

        if response.status().is_success() {
            let result = response
                .json::<QuotaPolicy>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))?;
            Ok(result)
        } else {
            let error = response
                .json::<ErrorResponse>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))?;
            Err(Error::Api {
                code: error.code,
                message: error.message,
                retryable: error.retryable,
            })
        }
    }

    /// First bounded quota page; continue with `list_quotas_page` even when empty.
    /// Filtered by provider and principal within the
    /// authenticated credential context. Pass `Some("generic")`
    /// as `provider` to match only policies without a provider
    /// scope, or a provider name for that provider. Pass
    /// `Some("any")` as `principal` to match only policies without
    /// a principal scope, or a caller id to match only policies
    /// scoped to that caller.
    pub async fn list_quotas(
        &self,
        provider: Option<&str>,
        principal: Option<&str>,
    ) -> Result<ListQuotasResponse, Error> {
        self.list_quotas_page(&QuotaQuery {
            provider: provider.map(str::to_owned),
            principal: principal.map(str::to_owned),
            ..QuotaQuery::default()
        })
        .await
    }

    /// Fetch one bounded page; follow `next_cursor` even when quotas is empty.
    pub async fn list_quotas_page(&self, query: &QuotaQuery) -> Result<ListQuotasResponse, Error> {
        let url = format!("{}/v1/quotas", self.base_url);

        let response = self
            .add_auth(self.client.get(&url))
            .query(query)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;

        if response.status().is_success() {
            let result = response
                .json::<ListQuotasResponse>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))?;
            Ok(result)
        } else {
            Err(Error::Http {
                status: response.status().as_u16(),
                message: "Failed to list quotas".to_string(),
            })
        }
    }

    /// Get a single quota policy by ID.
    ///
    /// Returns `None` if not found.
    pub async fn get_quota(&self, id: &str) -> Result<Option<QuotaPolicy>, Error> {
        let encoded_id = crate::encode_path_segment(id)?;
        let url = format!("{}/v1/quotas/{encoded_id}", self.base_url);

        let response = self
            .add_auth(self.client.get(&url))
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;

        if response.status().is_success() {
            let result = response
                .json::<QuotaPolicy>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))?;
            Ok(Some(result))
        } else if response.status() == reqwest::StatusCode::NOT_FOUND {
            Ok(None)
        } else {
            Err(Error::Http {
                status: response.status().as_u16(),
                message: "Failed to get quota".to_string(),
            })
        }
    }

    /// Update a quota policy.
    pub async fn update_quota(
        &self,
        id: &str,
        update: &UpdateQuotaRequest,
    ) -> Result<QuotaPolicy, Error> {
        let encoded_id = crate::encode_path_segment(id)?;
        let url = format!("{}/v1/quotas/{encoded_id}", self.base_url);

        let response = self
            .add_auth(self.client.put(&url))
            .json(update)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;

        if response.status().is_success() {
            let result = response
                .json::<QuotaPolicy>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))?;
            Ok(result)
        } else if response.status() == reqwest::StatusCode::NOT_FOUND {
            Err(Error::Http {
                status: 404,
                message: format!("Quota not found: {id}"),
            })
        } else {
            let error = response
                .json::<ErrorResponse>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))?;
            Err(Error::Api {
                code: error.code,
                message: error.message,
                retryable: error.retryable,
            })
        }
    }

    /// Delete a quota policy.
    pub async fn delete_quota(&self, id: &str) -> Result<(), Error> {
        let encoded_id = crate::encode_path_segment(id)?;
        let url = format!("{}/v1/quotas/{encoded_id}", self.base_url);

        let response = self
            .add_auth(self.client.delete(&url))
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;

        if response.status() == reqwest::StatusCode::NO_CONTENT {
            Ok(())
        } else if response.status() == reqwest::StatusCode::NOT_FOUND {
            Err(Error::Http {
                status: 404,
                message: format!("Quota not found: {id}"),
            })
        } else {
            Err(Error::Http {
                status: response.status().as_u16(),
                message: "Failed to delete quota".to_string(),
            })
        }
    }

    /// Get current usage statistics for a quota policy.
    pub async fn get_quota_usage(&self, id: &str) -> Result<QuotaUsage, Error> {
        let encoded_id = crate::encode_path_segment(id)?;
        let url = format!("{}/v1/quotas/{encoded_id}/usage", self.base_url);

        let response = self
            .add_auth(self.client.get(&url))
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;

        if response.status().is_success() {
            let result = response
                .json::<QuotaUsage>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))?;
            Ok(result)
        } else if response.status() == reqwest::StatusCode::NOT_FOUND {
            Err(Error::Http {
                status: 404,
                message: format!("Quota not found: {id}"),
            })
        } else {
            Err(Error::Http {
                status: response.status().as_u16(),
                message: "Failed to get quota usage".to_string(),
            })
        }
    }
}

#[cfg(test)]
mod contract_tests {
    use super::*;

    #[test]
    fn quota_requests_preserve_false_flags_and_empty_replacements() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../clients/contract-fixtures/quotas.json"
        ))
        .unwrap();
        let create: CreateQuotaRequest = serde_json::from_value(fixture["create"].clone()).unwrap();
        assert_eq!(serde_json::to_value(create).unwrap(), fixture["create"]);
        let update: UpdateQuotaRequest = serde_json::from_value(fixture["update"].clone()).unwrap();
        assert_eq!(serde_json::to_value(update).unwrap(), fixture["update"]);
        for case in fixture["structured"].as_array().unwrap() {
            let create: CreateQuotaRequest =
                serde_json::from_value(case["native_create"].clone()).unwrap();
            assert_eq!(serde_json::to_value(create).unwrap(), case["wire_create"]);
            let decoded: CreateQuotaRequest =
                serde_json::from_value(case["wire_create"].clone()).unwrap();
            assert_eq!(
                decoded.overage_behavior,
                case["native_create"]["overage_behavior"].as_str().unwrap()
            );
            let policy: QuotaPolicy =
                serde_json::from_value(case["wire_response"].clone()).unwrap();
            assert_eq!(policy.window, "120");
            assert_eq!(policy.overage_behavior, decoded.overage_behavior);
            let encoded = serde_json::to_value(policy).unwrap();
            for (field, expected) in case["wire_response"].as_object().unwrap() {
                assert_eq!(&encoded[field], expected, "response field {field}");
            }
            let update = UpdateQuotaRequest {
                overage_behavior: Some(decoded.overage_behavior),
                ..Default::default()
            };
            assert_eq!(
                serde_json::to_value(update).unwrap()["overage_behavior"],
                case["wire_create"]["overage_behavior"]
            );
        }
        let legacy: CreateQuotaRequest =
            serde_json::from_value(fixture["legacy_create"].clone()).unwrap();
        assert!(legacy.enabled.is_none());
        assert!(
            serde_json::to_value(legacy)
                .unwrap()
                .get("enabled")
                .is_none()
        );
    }
}
