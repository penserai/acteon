use crate::auth::context::{ScopedJson, ScopedQuery};
use std::collections::HashMap;
use std::path::Path;

use axum::Json;
use axum::extract::{self, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tracing::info;
use utoipa::{IntoParams, ToSchema};

use acteon_core::Action;
use acteon_core::coverage::{CoverageQuery, CoverageReport, build_report};
use acteon_rules::{RuleTraceEntry, SemanticMatchDetail};
use acteon_rules_yaml::YamlFrontend;

use crate::auth::identity::{CallerIdentity, TenantFilterError};
use crate::auth::role::Permission;

use super::AppState;
use super::schemas::{
    ErrorResponse, ReloadRequest, ReloadResponse, RuleSummary, SetEnabledRequest,
    SetEnabledResponse,
};

// ---------------------------------------------------------------------------
// Rule Playground types
// ---------------------------------------------------------------------------

/// Request body for evaluating rules without dispatching.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EvaluateRulesRequest {
    /// Namespace for the test action.
    #[schema(example = "default")]
    #[schema(ignore)]
    pub namespace: String,
    /// Tenant for the test action.
    #[schema(example = "acme")]
    #[schema(ignore)]
    pub tenant: String,
    /// Provider for the test action.
    #[schema(example = "email")]
    pub provider: String,
    /// Action type for the test action.
    #[schema(example = "notification")]
    pub action_type: String,
    /// Payload to evaluate against the rules.
    pub payload: serde_json::Value,
    /// Optional metadata for the test action.
    #[serde(default)]
    pub metadata: HashMap<String, String>,
    /// When `true`, includes disabled rules in the trace (marked as skipped).
    #[serde(default)]
    pub include_disabled: bool,
    /// When `true`, evaluates every rule even after the first match.
    #[serde(default)]
    pub evaluate_all: bool,
    /// Optional timestamp override for time-travel debugging of
    /// time-sensitive rules (maintenance windows, weekday restrictions, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluate_at: Option<DateTime<Utc>>,
    /// Optional state key overrides for testing state-dependent conditions
    /// without mutating real state.
    #[serde(default)]
    pub mock_state: HashMap<String, String>,
}

/// Per-rule trace entry in the evaluation response.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct RuleTraceEntryResponse {
    /// Name of the rule.
    pub rule_name: String,
    /// Rule priority (lower is evaluated first).
    pub priority: i32,
    /// Whether the rule is enabled.
    pub enabled: bool,
    /// Human-readable condition expression.
    pub condition_display: String,
    /// Evaluation result: `"matched"`, `"not_matched"`, `"skipped"`, or `"error"`.
    pub result: String,
    /// Time spent evaluating this rule in microseconds.
    pub evaluation_duration_us: u64,
    /// The action this rule would take (e.g. `"Deny"`, `"Suppress"`).
    pub action: String,
    /// Where the rule was loaded from (e.g. `"Inline"`, `"Yaml"`).
    pub source: String,
    /// Optional rule description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Reason the rule was skipped, if applicable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skip_reason: Option<String>,
    /// Error message if evaluation failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Details about semantic match evaluation, if the rule uses `SemanticMatch`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<Object>)]
    pub semantic_details: Option<SemanticMatchDetail>,
    /// The JSON merge patch this rule would apply (only for `Modify` rules in
    /// `evaluate_all` mode).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modify_patch: Option<serde_json::Value>,
    /// Cumulative payload after applying this rule's patch (only for `Modify`
    /// rules in `evaluate_all` mode).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modified_payload_preview: Option<serde_json::Value>,
}

/// Response from the rule evaluation playground.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EvaluateRulesResponse {
    /// The final verdict (`"allow"`, `"deny"`, `"suppress"`, `"modify"`, `"error"`).
    pub verdict: String,
    /// Name of the first rule that matched, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_rule: Option<String>,
    /// `true` when one or more rules produced an error during evaluation.
    #[serde(default)]
    pub has_errors: bool,
    /// Number of rules whose conditions were actually evaluated.
    pub total_rules_evaluated: usize,
    /// Number of rules that were skipped.
    pub total_rules_skipped: usize,
    /// Total wall-clock time for the entire evaluation in microseconds.
    pub evaluation_duration_us: u64,
    /// Per-rule trace entries in evaluation (priority) order.
    pub trace: Vec<RuleTraceEntryResponse>,
    /// Contextual information about the evaluation environment.
    pub context: serde_json::Value,
    /// When the matched rule is a `Modify` action, contains the resulting
    /// payload after applying the JSON merge patch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modified_payload: Option<serde_json::Value>,
}

impl From<RuleTraceEntry> for RuleTraceEntryResponse {
    fn from(e: RuleTraceEntry) -> Self {
        Self {
            rule_name: e.rule_name,
            priority: e.priority,
            enabled: e.enabled,
            condition_display: e.condition_display,
            result: e.result.as_str().to_owned(),
            evaluation_duration_us: e.evaluation_duration_us,
            action: e.action,
            source: e.source,
            description: e.description,
            skip_reason: e.skip_reason,
            error: e.error,
            semantic_details: e.semantic_details,
            modify_patch: e.modify_patch,
            modified_payload_preview: e.modified_payload_preview,
        }
    }
}

impl From<acteon_rules::RuleEvaluationTrace> for EvaluateRulesResponse {
    fn from(trace: acteon_rules::RuleEvaluationTrace) -> Self {
        Self {
            verdict: trace.verdict,
            matched_rule: trace.matched_rule,
            has_errors: trace.has_errors,
            total_rules_evaluated: trace.total_rules_evaluated,
            total_rules_skipped: trace.total_rules_skipped,
            evaluation_duration_us: trace.evaluation_duration_us,
            trace: trace.trace.into_iter().map(Into::into).collect(),
            context: serde_json::to_value(&trace.context).unwrap_or_default(),
            modified_payload: trace.modified_payload,
        }
    }
}

/// `GET /v1/rules` -- list all loaded rules.
///
/// Returns an array of rule summaries (name, priority, enabled, description).
#[utoipa::path(
    get,
    path = "/v1/rules",
    tag = "Rules",
    summary = "List rules",
    description = "Returns all loaded rules with their priority, enabled state, and description.",
    responses(
        (status = 200, description = "List of loaded rules", body = Vec<RuleSummary>)
    )
)]
pub async fn list_rules(
    State(state): State<AppState>,
    axum::Extension(_identity): axum::Extension<CallerIdentity>,
) -> impl IntoResponse {
    let gw = state.gateway.as_ref();
    let rules = gw.rules();

    let body: Vec<RuleSummary> = rules
        .iter()
        .map(|r| RuleSummary {
            name: r.name.clone(),
            priority: r.priority,
            enabled: r.enabled,
            description: r.description.clone(),
        })
        .collect();

    (StatusCode::OK, Json(body))
}

/// `POST /v1/rules/reload` -- reload rules from a YAML directory.
///
/// The rules directory path is provided in the JSON body.
#[utoipa::path(
    post,
    path = "/v1/rules/reload",
    tag = "Rules",
    summary = "Reload rules",
    description = "Replaces all loaded rules by scanning YAML files in the given directory.",
    request_body(content = ReloadRequest, description = "Directory containing YAML rule files"),
    responses(
        (status = 200, description = "Rules reloaded successfully", body = ReloadResponse),
        (status = 400, description = "Missing or invalid directory", body = ErrorResponse),
        (status = 403, description = "Forbidden", body = ErrorResponse),
        (status = 500, description = "Failed to parse rules", body = ErrorResponse)
    )
)]
pub async fn reload_rules(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    body: Option<Json<ReloadRequest>>,
) -> impl IntoResponse {
    if identity.role != crate::auth::role::Role::Admin {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!(ErrorResponse {
                error: "insufficient permissions: global rules reload requires admin role".into(),
            })),
        );
    }

    let requested_dir = body.and_then(|b| b.0.directory.clone());
    let (canonical_path, display_dir) =
        match resolve_rules_reload_dir(&state, requested_dir.as_deref()).await {
            Ok(resolved) => resolved,
            Err(err_resp) => return err_resp,
        };

    match state
        .gateway
        .load_rules_from_directory_async(canonical_path, vec![std::sync::Arc::new(YamlFrontend)])
        .await
    {
        Ok(count) => {
            info!(count, directory = %display_dir, "rules reloaded");
            (
                StatusCode::OK,
                Json(serde_json::json!(ReloadResponse {
                    reloaded: count,
                    directory: display_dir,
                })),
            )
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!(ErrorResponse {
                error: e.to_string(),
            })),
        ),
    }
}

/// Resolve and confine the directory passed to `POST /v1/rules/reload`.
///
/// - When `[rules].directory` is configured on the server, any supplied path
///   must canonicalize within that configured root (omitting `directory`
///   reloads the configured root directly).
/// - When `[rules].directory` is unset and authentication is enabled, caller-
///   supplied arbitrary filesystem paths are rejected.
async fn resolve_rules_reload_dir(
    state: &AppState,
    requested_dir: Option<&str>,
) -> Result<(std::path::PathBuf, String), (StatusCode, Json<serde_json::Value>)> {
    if let Some(configured_root) = state.config.rules.directory.as_deref() {
        let canonical_root = tokio::fs::canonicalize(Path::new(configured_root))
            .await
            .map_err(|_| {
                (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!(ErrorResponse {
                        error: "configured rules directory is unavailable".into(),
                    })),
                )
            })?;
        let target_str = requested_dir.unwrap_or(configured_root);
        let canonical_target = tokio::fs::canonicalize(Path::new(target_str))
            .await
            .map_err(|_| {
                (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!(ErrorResponse {
                        error: "invalid rules directory".into(),
                    })),
                )
            })?;
        if !canonical_target.starts_with(&canonical_root)
            || !tokio::fs::metadata(&canonical_target)
                .await
                .is_ok_and(|m| m.is_dir())
        {
            return Err((
                StatusCode::FORBIDDEN,
                Json(serde_json::json!(ErrorResponse {
                    error: "directory must be within the configured rules directory".into(),
                })),
            ));
        }
        return Ok((canonical_target, target_str.to_owned()));
    }

    if state.auth.is_some() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!(ErrorResponse {
                error: "no rules directory configured ([rules].directory is unset)".into(),
            })),
        ));
    }

    let Some(dir) = requested_dir else {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!(ErrorResponse {
                error: "missing 'directory' field in request body".into(),
            })),
        ));
    };

    let path = Path::new(dir);
    if !tokio::fs::metadata(path)
        .await
        .is_ok_and(|metadata| metadata.is_dir())
    {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!(ErrorResponse {
                error: format!("directory not found: {dir}"),
            })),
        ));
    }
    Ok((path.to_path_buf(), dir.to_owned()))
}

/// `PUT /v1/rules/{name}/enabled` -- enable or disable a rule by name.
#[utoipa::path(
    put,
    path = "/v1/rules/{name}/enabled",
    tag = "Rules",
    summary = "Toggle rule",
    description = "Enables or disables a rule by name.",
    params(
        ("name" = String, description = "Rule name")
    ),
    request_body(content = SetEnabledRequest, description = "Desired enabled state"),
    responses(
        (status = 200, description = "Rule toggled successfully", body = SetEnabledResponse),
        (status = 403, description = "Forbidden", body = ErrorResponse),
        (status = 404, description = "Rule not found", body = ErrorResponse)
    )
)]
pub async fn set_rule_enabled(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    extract::Path(name): extract::Path<String>,
    Json(body): Json<SetEnabledRequest>,
) -> impl IntoResponse {
    if identity.role != crate::auth::role::Role::Admin {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!(ErrorResponse {
                error: "insufficient permissions: toggling global rules requires admin role".into(),
            })),
        );
    }

    let gw = state.gateway.as_ref();

    let found = if body.enabled {
        gw.enable_rule(&name)
    } else {
        gw.disable_rule(&name)
    };

    if found {
        let status = if body.enabled { "enabled" } else { "disabled" };
        (
            StatusCode::OK,
            Json(serde_json::json!(SetEnabledResponse {
                name,
                enabled: body.enabled,
                status: status.into(),
            })),
        )
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!(ErrorResponse {
                error: format!("rule not found: {name}"),
            })),
        )
    }
}

/// `POST /v1/rules/evaluate` -- evaluate rules against a test action without dispatching.
///
/// This is a read-only debugging endpoint that returns a detailed trace of how
/// the rule engine would process the given action, without executing any side
/// effects.
#[utoipa::path(
    post,
    path = "/v1/rules/evaluate",
    tag = "Rules",
    summary = "Evaluate rules (playground)",
    description = "Evaluates the loaded rules against a test action and returns a detailed trace. No side effects are executed.",
    request_body(content = EvaluateRulesRequest, description = "Test action to evaluate"),
    responses(
        (status = 200, description = "Rule evaluation trace", body = EvaluateRulesResponse),
        (status = 400, description = "Invalid request", body = ErrorResponse),
        (status = 403, description = "Forbidden", body = ErrorResponse),
        (status = 500, description = "Internal error", body = ErrorResponse)
    )
)]
pub async fn evaluate_rules(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    ScopedJson(req): ScopedJson<EvaluateRulesRequest>,
) -> impl IntoResponse {
    if !identity.role.has_permission(Permission::RulesTest) {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!(ErrorResponse {
                error: "insufficient permissions: rules testing requires appropriate role".into(),
            })),
        );
    }

    // Tenant scoping: a caller may only evaluate rules against a
    // (namespace, tenant) its grants cover — the trace would otherwise
    // leak how another tenant's rules apply to a crafted action.
    if !identity.can_manage_scope(&req.tenant, &req.namespace) {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!(ErrorResponse {
                error: format!(
                    "forbidden: no grant covers tenant={} namespace={}",
                    req.tenant, req.namespace
                ),
            })),
        );
    }

    let action = Action::new(
        req.namespace,
        req.tenant,
        req.provider,
        req.action_type,
        req.payload,
    )
    .with_metadata(acteon_core::ActionMetadata {
        labels: req.metadata,
    });

    let gw = state.gateway.as_ref();
    match gw
        .evaluate_rules(
            &action,
            req.include_disabled,
            req.evaluate_all,
            req.evaluate_at,
            req.mock_state,
        )
        .await
    {
        Ok(trace) => {
            let resp: EvaluateRulesResponse = trace.into();
            (StatusCode::OK, Json(serde_json::json!(resp)))
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!(ErrorResponse {
                error: e.to_string(),
            })),
        ),
    }
}

// ---------------------------------------------------------------------------
// Rule coverage
// ---------------------------------------------------------------------------

/// Query parameters for the rule coverage endpoint.
#[derive(Debug, Deserialize, IntoParams)]
pub struct CoverageParams {
    /// Filter by namespace.
    #[param(ignore)]
    pub namespace: Option<String>,
    /// Filter by tenant.
    #[param(ignore)]
    pub tenant: Option<String>,
    /// Start of time range (RFC 3339). Defaults to 7 days ago.
    pub from: Option<DateTime<Utc>>,
    /// End of time range (RFC 3339). Defaults to now.
    pub to: Option<DateTime<Utc>>,
}

/// `GET /v1/rules/coverage` -- analyze rule coverage from the audit trail.
///
/// Aggregates audit records by (namespace, tenant, provider, `action_type`,
/// `matched_rule`) within the requested time window and cross-references the
/// result with the currently-loaded rule set. No raw audit records are
/// returned — only the aggregated report.
#[utoipa::path(
    get,
    path = "/v1/rules/coverage",
    tag = "Rules",
    summary = "Analyze rule coverage",
    description = "Returns a coverage matrix across (namespace, tenant, provider, action_type) showing which combinations matched a rule in the scanned window and which did not. Dead-rule detection is window-scoped — a rule listed as unmatched may still fire outside the scanned window.",
    params(CoverageParams),
    responses(
        (status = 200, description = "Coverage report", body = CoverageReport),
        (status = 404, description = "Analytics not available", body = ErrorResponse),
        (status = 403, description = "Tenant access denied", body = ErrorResponse)
    )
)]
pub async fn rule_coverage(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    ScopedQuery(params): ScopedQuery<CoverageParams>,
) -> impl IntoResponse {
    let Some(ref analytics) = state.analytics else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!(ErrorResponse {
                error: "analytics is not available (audit may be disabled)".into(),
            })),
        );
    };

    // Enforce tenant access. A named tenant is pinned exactly; an unnamed
    // scoped caller gets a hierarchical authorization scope so coverage
    // aggregates across the union of their granted subtrees.
    let resolved = match identity.resolve_tenant_query_scope(params.tenant.as_deref()) {
        Ok(resolved) => resolved,
        Err(TenantFilterError::NotGranted(requested)) => {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!(ErrorResponse {
                    error: format!("no grant covers tenant={requested}"),
                })),
            );
        }
    };

    let query = CoverageQuery {
        namespace: params.namespace,
        tenant: resolved.tenant,
        from: params.from,
        to: params.to,
        tenant_scope: resolved.scope,
    };

    let aggregates = match analytics.rule_coverage(&query).await {
        Ok(a) => a,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!(ErrorResponse {
                    error: e.to_string(),
                })),
            );
        }
    };

    // Effective time window (same defaults the backends use).
    let now = Utc::now();
    let scanned_from = query
        .from
        .unwrap_or_else(|| now - chrono::Duration::days(7));
    let scanned_to = query.to.unwrap_or(now);

    // Build the report using the currently-loaded rules.
    let gw = state.gateway.as_ref();
    let rules: Vec<(String, bool)> = gw
        .rules()
        .iter()
        .map(|r| (r.name.clone(), r.enabled))
        .collect();

    let report: CoverageReport = build_report(&aggregates, &rules, scanned_from, scanned_to);

    (StatusCode::OK, Json(serde_json::json!(report)))
}

crate::auth::context::scoped_body!(EvaluateRulesRequest);
