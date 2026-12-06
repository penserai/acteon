use std::collections::HashMap;

use acteon_ops::acteon_client::{
    CreateProfileRequest, CreateQuotaRequest, CreateRecurringAction, CreateRetentionRequest,
    CreateSilenceRequest, CreateTemplateRequest, RenderPreviewRequest, UpdateProfileRequest,
    UpdateQuotaRequest, UpdateRecurringAction, UpdateRetentionRequest, UpdateSilenceRequest,
    UpdateTemplateRequest,
};
use rmcp::{
    ErrorData as McpError,
    model::{CallToolResult, ContentBlock as Content},
};

// ---------------------------------------------------------------------------
// JSON value extraction helpers (for types that only derive Serialize)
// ---------------------------------------------------------------------------

pub(super) fn val_str(v: &serde_json::Value, key: &str) -> Result<String, McpError> {
    v.get(key)
        .and_then(serde_json::Value::as_str)
        .map(ToString::to_string)
        .ok_or_else(|| mcp_err(format!("missing or invalid field '{key}'")))
}

pub(super) fn val_opt_str(v: &serde_json::Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(serde_json::Value::as_str)
        .map(ToString::to_string)
}

pub(super) fn val_u64(v: &serde_json::Value, key: &str) -> Result<u64, McpError> {
    v.get(key)
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| mcp_err(format!("missing or invalid field '{key}'")))
}

pub(super) fn val_opt_u64(v: &serde_json::Value, key: &str) -> Option<u64> {
    v.get(key).and_then(serde_json::Value::as_u64)
}

pub(super) fn val_opt_bool(v: &serde_json::Value, key: &str) -> Option<bool> {
    v.get(key).and_then(serde_json::Value::as_bool)
}

pub(super) fn val_bool_or(v: &serde_json::Value, key: &str, default: bool) -> bool {
    v.get(key)
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(default)
}

pub(super) fn val_json(v: &serde_json::Value, key: &str) -> Result<serde_json::Value, McpError> {
    v.get(key)
        .cloned()
        .ok_or_else(|| mcp_err(format!("missing field '{key}'")))
}

pub(super) fn val_opt_json(v: &serde_json::Value, key: &str) -> Option<serde_json::Value> {
    v.get(key).cloned()
}

pub(super) fn val_hashmap(v: &serde_json::Value, key: &str) -> HashMap<String, String> {
    v.get(key)
        .and_then(serde_json::Value::as_object)
        .map(|obj| {
            obj.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn val_opt_hashmap_str(
    v: &serde_json::Value,
    key: &str,
) -> Option<HashMap<String, String>> {
    v.get(key)
        .and_then(serde_json::Value::as_object)
        .map(|obj| {
            obj.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
}

pub(super) fn val_opt_hashmap_json(
    v: &serde_json::Value,
    key: &str,
) -> Option<HashMap<String, serde_json::Value>> {
    v.get(key)
        .and_then(serde_json::Value::as_object)
        .map(|obj| obj.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
}

pub(super) fn val_hashmap_json(
    v: &serde_json::Value,
    key: &str,
) -> Result<HashMap<String, serde_json::Value>, McpError> {
    v.get(key)
        .and_then(serde_json::Value::as_object)
        .map(|obj| obj.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .ok_or_else(|| mcp_err(format!("missing or invalid field '{key}'")))
}

// ---------------------------------------------------------------------------
// Struct builders from serde_json::Value (for types without Deserialize)
// ---------------------------------------------------------------------------

pub(super) fn build_create_recurring(
    v: &serde_json::Value,
) -> Result<CreateRecurringAction, McpError> {
    Ok(CreateRecurringAction {
        provider: val_str(v, "provider")?,
        action_type: val_str(v, "action_type")?,
        payload: val_json(v, "payload")?,
        cron_expression: val_str(v, "cron_expression")?,
        name: val_opt_str(v, "name"),
        timezone: val_opt_str(v, "timezone"),
        metadata: val_hashmap(v, "metadata"),
        end_date: val_opt_str(v, "end_date"),
        description: val_opt_str(v, "description"),
        dedup_key: val_opt_str(v, "dedup_key"),
        labels: val_hashmap(v, "labels"),
    })
}

pub(super) fn build_update_recurring(v: &serde_json::Value) -> UpdateRecurringAction {
    UpdateRecurringAction {
        name: val_opt_str(v, "name"),
        payload: val_opt_json(v, "payload"),
        metadata: v.get("metadata").and_then(|v| v.as_object()).map(|obj| {
            obj.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        }),
        cron_expression: val_opt_str(v, "cron_expression"),
        timezone: val_opt_str(v, "timezone"),
        end_date: val_opt_str(v, "end_date"),
        description: val_opt_str(v, "description"),
        dedup_key: val_opt_str(v, "dedup_key"),
        labels: val_opt_hashmap_str(v, "labels"),
    }
}

pub(super) fn build_create_quota(v: &serde_json::Value) -> Result<CreateQuotaRequest, McpError> {
    Ok(CreateQuotaRequest {
        enabled: val_opt_bool(v, "enabled"),
        provider: val_opt_str(v, "provider"),
        principal: val_opt_str(v, "principal"),
        per_principal: val_bool_or(v, "per_principal", false),
        max_actions: val_u64(v, "max_actions")?,
        window: val_str(v, "window")?,
        overage_behavior: val_str(v, "overage_behavior")?,
        description: val_opt_str(v, "description"),
        labels: val_opt_hashmap_str(v, "labels"),
    })
}

pub(super) fn build_update_quota(v: &serde_json::Value) -> UpdateQuotaRequest {
    UpdateQuotaRequest {
        max_actions: val_opt_u64(v, "max_actions"),
        window: val_opt_str(v, "window"),
        overage_behavior: val_opt_str(v, "overage_behavior"),
        description: val_opt_str(v, "description"),
        enabled: val_opt_bool(v, "enabled"),
        per_principal: val_opt_bool(v, "per_principal"),
        labels: val_opt_hashmap_str(v, "labels"),
    }
}

pub(super) fn build_create_retention(v: &serde_json::Value) -> CreateRetentionRequest {
    CreateRetentionRequest {
        timeline_ttl_seconds: val_opt_u64(v, "timeline_ttl_seconds"),
        cdc_ledger_ttl_seconds: val_opt_u64(v, "cdc_ledger_ttl_seconds"),
        cdc_archive_ttl_seconds: val_opt_u64(v, "cdc_archive_ttl_seconds"),

        audit_ttl_seconds: val_opt_u64(v, "audit_ttl_seconds"),
        state_ttl_seconds: val_opt_u64(v, "state_ttl_seconds"),
        event_ttl_seconds: val_opt_u64(v, "event_ttl_seconds"),
        compliance_hold: val_bool_or(v, "compliance_hold", false),
        description: val_opt_str(v, "description"),
        labels: val_opt_hashmap_str(v, "labels"),
    }
}

pub(super) fn build_update_retention(v: &serde_json::Value) -> UpdateRetentionRequest {
    UpdateRetentionRequest {
        timeline_ttl_seconds: val_opt_u64(v, "timeline_ttl_seconds"),
        cdc_ledger_ttl_seconds: val_opt_u64(v, "cdc_ledger_ttl_seconds"),
        cdc_archive_ttl_seconds: val_opt_u64(v, "cdc_archive_ttl_seconds"),
        enabled: val_opt_bool(v, "enabled"),
        audit_ttl_seconds: val_opt_u64(v, "audit_ttl_seconds"),
        state_ttl_seconds: val_opt_u64(v, "state_ttl_seconds"),
        event_ttl_seconds: val_opt_u64(v, "event_ttl_seconds"),
        compliance_hold: val_opt_bool(v, "compliance_hold"),
        description: val_opt_str(v, "description"),
        labels: val_opt_hashmap_str(v, "labels"),
    }
}

pub(super) fn build_create_silence(
    v: &serde_json::Value,
) -> Result<CreateSilenceRequest, McpError> {
    // Parse matchers array: [{"name": "severity", "value": "warning", "op": "equal"}, ...]
    let matchers_val = v
        .get("matchers")
        .and_then(|m| m.as_array())
        .ok_or_else(|| mcp_err("'matchers' array is required"))?;
    let mut matchers = Vec::with_capacity(matchers_val.len());
    for m in matchers_val {
        let name = m
            .get("name")
            .and_then(|n| n.as_str())
            .ok_or_else(|| mcp_err("matcher 'name' is required"))?;
        let value = m.get("value").and_then(|n| n.as_str()).unwrap_or("");
        let op = match m.get("op").and_then(|o| o.as_str()).unwrap_or("equal") {
            "equal" => acteon_core::MatchOp::Equal,
            "not_equal" => acteon_core::MatchOp::NotEqual,
            "regex" => acteon_core::MatchOp::Regex,
            "not_regex" => acteon_core::MatchOp::NotRegex,
            other => return Err(mcp_err(format!("unknown match op: {other}"))),
        };
        let matcher = acteon_core::SilenceMatcher::new(name, value, op).map_err(mcp_err)?;
        matchers.push(matcher);
    }

    // Parse optional datetime fields.
    let starts_at = val_opt_str(v, "starts_at")
        .map(|s| s.parse::<chrono::DateTime<chrono::Utc>>())
        .transpose()
        .map_err(|e| mcp_err(format!("invalid starts_at: {e}")))?;
    let ends_at = val_opt_str(v, "ends_at")
        .map(|s| s.parse::<chrono::DateTime<chrono::Utc>>())
        .transpose()
        .map_err(|e| mcp_err(format!("invalid ends_at: {e}")))?;

    Ok(CreateSilenceRequest {
        matchers,
        comment: val_str(v, "comment")?,
        starts_at,
        ends_at,
        duration_seconds: val_opt_u64(v, "duration_seconds"),
    })
}

pub(super) fn build_update_silence(
    v: &serde_json::Value,
) -> Result<UpdateSilenceRequest, McpError> {
    let ends_at = val_opt_str(v, "ends_at")
        .map(|s| s.parse::<chrono::DateTime<chrono::Utc>>())
        .transpose()
        .map_err(|e| mcp_err(format!("invalid ends_at: {e}")))?;
    Ok(UpdateSilenceRequest {
        ends_at,
        comment: val_opt_str(v, "comment"),
    })
}

pub(super) fn build_create_template(
    v: &serde_json::Value,
) -> Result<CreateTemplateRequest, McpError> {
    Ok(CreateTemplateRequest {
        name: val_str(v, "name")?,

        content: val_str(v, "content")?,
        description: val_opt_str(v, "description"),
        labels: val_opt_hashmap_str(v, "labels"),
    })
}

pub(super) fn build_update_template(v: &serde_json::Value) -> UpdateTemplateRequest {
    UpdateTemplateRequest {
        content: val_opt_str(v, "content"),
        description: val_opt_str(v, "description"),
        labels: val_opt_hashmap_str(v, "labels"),
    }
}

pub(super) fn build_create_profile(
    v: &serde_json::Value,
) -> Result<CreateProfileRequest, McpError> {
    Ok(CreateProfileRequest {
        name: val_str(v, "name")?,

        fields: val_hashmap_json(v, "fields")?,
        description: val_opt_str(v, "description"),
        labels: val_opt_hashmap_str(v, "labels"),
    })
}

pub(super) fn build_update_profile(v: &serde_json::Value) -> UpdateProfileRequest {
    UpdateProfileRequest {
        fields: val_opt_hashmap_json(v, "fields"),
        description: val_opt_str(v, "description"),
        labels: val_opt_hashmap_str(v, "labels"),
    }
}

pub(super) fn build_render_preview(
    v: &serde_json::Value,
) -> Result<RenderPreviewRequest, McpError> {
    Ok(RenderPreviewRequest {
        profile: val_str(v, "profile")?,

        payload: val_json(v, "payload")?,
    })
}

// ---------------------------------------------------------------------------
// Parameter types
// ---------------------------------------------------------------------------

pub(super) fn mcp_err(msg: impl std::fmt::Display) -> McpError {
    McpError::internal_error(msg.to_string(), None)
}

// ---------------------------------------------------------------------------
// Bus tool helpers
// ---------------------------------------------------------------------------

/// Render a `Result<T, E>` from a bus client call into the MCP success/error
/// shape, where `T: Serialize` and `E: Display`. Used by the bus tool family
/// to keep each match arm readable.
pub(super) fn ok_or_err<T, E>(result: Result<T, E>) -> Result<CallToolResult, McpError>
where
    T: serde::Serialize,
    E: std::fmt::Display,
{
    match result {
        Ok(v) => {
            let json = serde_json::to_string_pretty(&v).map_err(mcp_err)?;
            Ok(CallToolResult::success(vec![Content::text(json)]))
        }
        Err(e) => Ok(CallToolResult::error(vec![Content::text(e.to_string())])),
    }
}

/// Require a resource ID within the credential's context.
pub(super) fn required_resource_id<'a>(
    id: Option<&'a String>,
    action: &str,
) -> Result<&'a str, McpError> {
    id.map(String::as_str)
        .ok_or_else(|| mcp_err(format!("required id is missing for {action}")))
}
