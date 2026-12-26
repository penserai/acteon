use crate::auth::context::{ScopedJson, ScopedQuery};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use acteon_core::{ChainConfig, ChainStatus, DagResponse, StepKind};
use acteon_state::{KeyKind, StateKey};

use super::AppState;
use super::schemas::ErrorResponse;
use crate::auth::identity::CallerIdentity;

/// Build a `403 Forbidden` response for a caller whose grants don't cover
/// the requested `(namespace, tenant)`.
fn tenant_forbidden(namespace: &str, tenant: &str) -> axum::response::Response {
    (
        StatusCode::FORBIDDEN,
        Json(ErrorResponse {
            error: format!("forbidden: no grant covers tenant={tenant} namespace={namespace}"),
        }),
    )
        .into_response()
}

const fn default_chain_limit() -> usize {
    100
}

/// Query parameters for listing chain executions.
#[derive(Debug, Deserialize, IntoParams)]
pub struct ChainQueryParams {
    /// Namespace to filter by.
    #[param(ignore)]
    pub namespace: String,
    /// Tenant to filter by.
    #[param(ignore)]
    pub tenant: String,
    /// Optional status filter: `"running"`, `"completed"`, `"failed"`, `"cancelled"`, `"timed_out"`, `"waiting_sub_chain"`.
    pub status: Option<String>,
    /// Maximum number of candidate entries to examine (1..=100; default: 100).
    #[serde(default = "default_chain_limit")]
    pub limit: usize,
    /// Opaque continuation cursor from the previous page.
    #[serde(default)]
    pub cursor: Option<String>,
}

/// Namespace/tenant query for chain detail endpoints.
#[derive(Debug, Deserialize, IntoParams)]
pub struct ChainNamespaceParams {
    /// Namespace.
    #[param(ignore)]
    pub namespace: String,
    /// Tenant.
    #[param(ignore)]
    pub tenant: String,
}

/// Request body for cancelling a chain.
#[derive(Debug, Deserialize, ToSchema)]
pub struct ChainCancelRequest {
    /// Namespace of the chain.
    #[schema(ignore)]
    pub namespace: String,
    /// Tenant of the chain.
    #[schema(ignore)]
    pub tenant: String,
    /// Optional reason for cancellation.
    #[serde(default)]
    pub reason: Option<String>,
    /// Optional identifier of who cancelled the chain.
    #[serde(default)]
    pub cancelled_by: Option<String>,
}

/// Summary of a chain execution for list responses.
#[derive(Debug, Serialize, ToSchema)]
pub struct ChainSummary {
    /// Unique chain execution ID.
    pub chain_id: String,
    /// Name of the chain configuration.
    pub chain_name: String,
    /// Current status.
    pub status: String,
    /// Current step index (0-based).
    pub current_step: usize,
    /// Total number of steps.
    pub total_steps: usize,
    /// When the chain started.
    pub started_at: DateTime<Utc>,
    /// When the chain was last updated.
    pub updated_at: DateTime<Utc>,
    /// Parent chain ID if this chain was spawned as a sub-chain.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_chain_id: Option<String>,
}

/// Response for listing chain executions.
#[derive(Debug, Serialize, ToSchema)]
pub struct ListChainsResponse {
    /// List of chain execution summaries.
    pub chains: Vec<ChainSummary>,
    /// Continuation cursor for the next page, if more candidates may exist.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    /// Number of candidate rows examined within this request's budget.
    pub examined: usize,
    /// Whether discovery is advancing legacy index migration.
    pub index_migration: bool,
}

/// Detailed status of a single chain step.
#[derive(Debug, Serialize, ToSchema)]
pub struct ChainStepStatus {
    /// Step name.
    pub name: String,
    /// Provider used for this step.
    pub provider: String,
    /// Step status: `"pending"`, `"completed"`, `"failed"`, `"skipped"`, `"waiting_sub_chain"`.
    pub status: String,
    /// Response body from the provider (if completed).
    #[schema(value_type = Option<Object>)]
    pub response_body: Option<serde_json::Value>,
    /// Error message (if failed).
    pub error: Option<String>,
    /// When this step completed.
    pub completed_at: Option<DateTime<Utc>>,
    /// Sub-chain name if this step invokes a sub-chain.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub_chain: Option<String>,
    /// Running child chain execution ID (if this sub-chain step has spawned a child).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub child_chain_id: Option<String>,
    /// Current attempt number (1-based) when a retry policy is configured.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u32>,
    /// Maximum retry count from the step's retry policy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_retries: Option<u32>,
}

/// Full detail response for a chain execution.
#[derive(Debug, Serialize, ToSchema)]
pub struct ChainDetailResponse {
    /// Durable wait details, including retained provider receipt identities.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<Object>)]
    pub wait_state: Option<serde_json::Value>,

    /// Unique chain execution ID.
    pub chain_id: String,
    /// Namespace the chain belongs to.
    pub namespace: String,
    /// Tenant the chain belongs to.
    pub tenant: String,
    /// Name of the chain configuration.
    pub chain_name: String,
    /// Current status.
    pub status: String,
    /// Current step index (0-based).
    pub current_step: usize,
    /// Total number of steps.
    pub total_steps: usize,
    /// Per-step status details.
    pub steps: Vec<ChainStepStatus>,
    /// When the chain started.
    pub started_at: DateTime<Utc>,
    /// When the chain was last updated.
    pub updated_at: DateTime<Utc>,
    /// When the chain will time out.
    pub expires_at: Option<DateTime<Utc>>,
    /// Reason for cancellation (if cancelled).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancel_reason: Option<String>,
    /// Who cancelled the chain (if cancelled).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancelled_by: Option<String>,
    /// The ordered list of step names that were executed (the branch path taken).
    /// Empty for chains that haven't started or for legacy chains without path tracking.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub execution_path: Vec<String>,
    /// Parent chain ID if this chain was spawned as a sub-chain.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_chain_id: Option<String>,
    /// IDs of child chains spawned by sub-chain steps in this chain.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub child_chain_ids: Vec<String>,
}

pub(crate) fn parse_status_filter(s: &str) -> Option<ChainStatus> {
    match s {
        "running" => Some(ChainStatus::Running),
        "completed" => Some(ChainStatus::Completed),
        "failed" => Some(ChainStatus::Failed),
        "cancelled" => Some(ChainStatus::Cancelled),
        "timed_out" => Some(ChainStatus::TimedOut),
        "waiting_sub_chain" => Some(ChainStatus::WaitingSubChain),
        "waiting_parallel" => Some(ChainStatus::WaitingParallel),
        "waiting_timer" => Some(ChainStatus::WaitingTimer),
        "waiting_signal" => Some(ChainStatus::WaitingSignal),
        "waiting_worker" => Some(ChainStatus::WaitingWorker),
        "waiting_provider" => Some(ChainStatus::WaitingProvider),
        _ => None,
    }
}

pub(crate) fn status_to_string(s: &ChainStatus) -> String {
    match s {
        ChainStatus::Running => "running".into(),
        ChainStatus::Completed => "completed".into(),
        ChainStatus::Failed => "failed".into(),
        ChainStatus::Cancelled => "cancelled".into(),
        ChainStatus::TimedOut => "timed_out".into(),
        ChainStatus::WaitingSubChain => "waiting_sub_chain".into(),
        ChainStatus::WaitingParallel => "waiting_parallel".into(),
        ChainStatus::WaitingTimer => "waiting_timer".into(),
        ChainStatus::WaitingSignal => "waiting_signal".into(),
        ChainStatus::WaitingWorker => "waiting_worker".into(),
        ChainStatus::WaitingProvider => "waiting_provider".into(),
    }
}

/// `GET /v1/chains` -- list chain executions.
#[utoipa::path(
    get,
    path = "/v1/chains",
    tag = "Chains",
    summary = "List chain executions",
    description = "Returns chain executions filtered by namespace, tenant, and optional status.",
    params(ChainQueryParams),
    responses(
        (status = 200, description = "Chain list", body = ListChainsResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
    )
)]
pub async fn list_chains(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    ScopedQuery(params): ScopedQuery<ChainQueryParams>,
) -> impl IntoResponse {
    if !identity.can_manage_scope(&params.tenant, &params.namespace) {
        return tenant_forbidden(&params.namespace, &params.tenant);
    }
    if !(1..=100).contains(&params.limit) {
        return (
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                error: "limit must be between 1 and 100".into(),
            }),
        )
            .into_response();
    }
    let gw = state.gateway.as_ref();
    let status_filter = params.status.as_deref().and_then(parse_status_filter);

    match gw
        .list_chains_page(
            &params.namespace,
            &params.tenant,
            status_filter.as_ref(),
            params.cursor.as_deref(),
            params.limit,
        )
        .await
    {
        Ok(page) => {
            let summaries: Vec<ChainSummary> = page
                .entries
                .iter()
                .map(|c| ChainSummary {
                    chain_id: c.chain_id.clone(),
                    chain_name: c.chain_name.clone(),
                    status: status_to_string(&c.status),
                    current_step: c.current_step,
                    total_steps: c.total_steps,
                    started_at: c.started_at,
                    updated_at: c.updated_at,
                    parent_chain_id: c.parent_chain_id.clone(),
                })
                .collect();
            (
                StatusCode::OK,
                Json(ListChainsResponse {
                    chains: summaries,
                    next_cursor: page.next_cursor,
                    examined: page.examined,
                    index_migration: page.index_migration,
                }),
            )
                .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: e.to_string(),
            }),
        )
            .into_response(),
    }
}

/// `GET /v1/chains/{chain_id}` -- get chain execution details.
#[utoipa::path(
    get,
    path = "/v1/chains/{chain_id}",
    tag = "Chains",
    summary = "Get chain execution status",
    description = "Returns full details of a chain execution including step results.",
    params(
        ("chain_id" = String, Path, description = "Chain execution ID"),
        ChainNamespaceParams,
    ),
    responses(
        (status = 200, description = "Chain details", body = ChainDetailResponse),
        (status = 404, description = "Chain not found", body = ErrorResponse),
    )
)]
pub async fn get_chain(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    Path(chain_id): Path<String>,
    ScopedQuery(params): ScopedQuery<ChainNamespaceParams>,
) -> impl IntoResponse {
    if !identity.can_manage_scope(&params.tenant, &params.namespace) {
        return tenant_forbidden(&params.namespace, &params.tenant);
    }
    let gw = state.gateway.as_ref();

    match gw
        .get_chain_status(&params.namespace, &params.tenant, &chain_id)
        .await
    {
        Ok(Some(chain_state)) => {
            // Try to load the chain config for retry metadata.
            let chain_config = gw.execution_config(&chain_state).await.ok().flatten();

            // Build per-step status from the chain config and results.
            let steps: Vec<ChainStepStatus> = (0..chain_state.total_steps)
                .map(|i| {
                    let result = chain_state.step_results.get(i).and_then(|r| r.as_ref());
                    let step_name =
                        result.map_or_else(|| format!("step-{i}"), |r| r.step_name.clone());
                    let (status, resp_body, error, completed) = if let Some(r) = result {
                        let s = if r.success { "completed" } else { "failed" };
                        (
                            s.to_string(),
                            r.response_body.clone(),
                            r.error.clone(),
                            Some(r.completed_at),
                        )
                    } else {
                        ("pending".to_string(), None, None, None)
                    };

                    // Retry metadata from state + config.
                    let attempt = chain_state.step_attempts.get(i).copied().filter(|&a| a > 0);
                    let max_retries = chain_config
                        .as_ref()
                        .and_then(|c| c.steps.get(i))
                        .and_then(|s| s.retry.as_ref())
                        .map(|r| r.max_retries);

                    ChainStepStatus {
                        name: step_name,
                        provider: String::new(),
                        status,
                        response_body: resp_body,
                        error,
                        completed_at: completed,
                        sub_chain: None,
                        child_chain_id: None,
                        attempt,
                        max_retries,
                    }
                })
                .collect();

            let detail = ChainDetailResponse {
                wait_state: chain_state
                    .wait_state
                    .as_ref()
                    .and_then(|wait| serde_json::to_value(wait).ok()),
                chain_id: chain_state.chain_id,
                namespace: chain_state.namespace,
                tenant: chain_state.tenant,
                chain_name: chain_state.chain_name,
                status: status_to_string(&chain_state.status),
                current_step: chain_state.current_step,
                total_steps: chain_state.total_steps,
                steps,
                started_at: chain_state.started_at,
                updated_at: chain_state.updated_at,
                expires_at: chain_state.expires_at,
                cancel_reason: chain_state.cancel_reason,
                cancelled_by: chain_state.cancelled_by,
                execution_path: chain_state.execution_path,
                parent_chain_id: chain_state.parent_chain_id,
                child_chain_ids: chain_state.child_chain_ids,
            };
            (StatusCode::OK, Json(detail)).into_response()
        }
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(ErrorResponse {
                error: format!("chain not found: {chain_id}"),
            }),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: e.to_string(),
            }),
        )
            .into_response(),
    }
}

/// `POST /v1/chains/{chain_id}/cancel` -- cancel a running chain.
#[utoipa::path(
    post,
    path = "/v1/chains/{chain_id}/cancel",
    tag = "Chains",
    summary = "Cancel a running chain",
    description = "Cancels a running chain execution. Returns an error if already completed/failed.",
    params(("chain_id" = String, Path, description = "Chain execution ID")),
    responses(
        (status = 200, description = "Chain cancelled", body = ChainDetailResponse),
        (status = 404, description = "Chain not found", body = ErrorResponse),
        (status = 409, description = "Chain already finished", body = ErrorResponse),
    )
)]
pub async fn cancel_chain(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    Path(chain_id): Path<String>,
    ScopedJson(params): ScopedJson<ChainCancelRequest>,
) -> impl IntoResponse {
    if !identity.can_manage_scope(&params.tenant, &params.namespace) {
        return tenant_forbidden(&params.namespace, &params.tenant);
    }
    let gw = state.gateway.as_ref();

    match gw
        .cancel_chain(
            &params.namespace,
            &params.tenant,
            &chain_id,
            params.reason,
            params.cancelled_by,
        )
        .await
    {
        Ok(chain_state) => {
            let detail = ChainDetailResponse {
                wait_state: chain_state
                    .wait_state
                    .as_ref()
                    .and_then(|wait| serde_json::to_value(wait).ok()),
                chain_id: chain_state.chain_id,
                namespace: chain_state.namespace,
                tenant: chain_state.tenant,
                chain_name: chain_state.chain_name,
                status: status_to_string(&chain_state.status),
                current_step: chain_state.current_step,
                total_steps: chain_state.total_steps,
                steps: Vec::new(),
                started_at: chain_state.started_at,
                updated_at: chain_state.updated_at,
                expires_at: chain_state.expires_at,
                cancel_reason: chain_state.cancel_reason,
                cancelled_by: chain_state.cancelled_by,
                execution_path: chain_state.execution_path,
                parent_chain_id: chain_state.parent_chain_id,
                child_chain_ids: chain_state.child_chain_ids,
            };
            (StatusCode::OK, Json(detail)).into_response()
        }
        Err(e) => {
            let msg = e.to_string();
            if msg.contains("not found") {
                (StatusCode::NOT_FOUND, Json(ErrorResponse { error: msg })).into_response()
            } else if msg.contains("not running") {
                (StatusCode::CONFLICT, Json(ErrorResponse { error: msg })).into_response()
            } else {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ErrorResponse { error: msg }),
                )
                    .into_response()
            }
        }
    }
}

/// `GET /v1/chains/{chain_id}/dag` -- get DAG visualization for a chain instance.
#[utoipa::path(
    get,
    path = "/v1/chains/{chain_id}/dag",
    tag = "Chains",
    summary = "Get chain DAG visualization",
    description = "Returns a DAG representation of a running or completed chain instance for visualization.",
    params(
        ("chain_id" = String, Path, description = "Chain execution ID"),
        ChainNamespaceParams,
    ),
    responses(
        (status = 200, description = "Chain DAG", body = Object),
        (status = 404, description = "Chain not found", body = ErrorResponse),
    )
)]
pub async fn get_chain_dag(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    Path(chain_id): Path<String>,
    ScopedQuery(params): ScopedQuery<ChainNamespaceParams>,
) -> impl IntoResponse {
    if !identity.can_manage_scope(&params.tenant, &params.namespace) {
        return tenant_forbidden(&params.namespace, &params.tenant);
    }
    let gw = state.gateway.as_ref();

    // Load the chain state to find the chain name and build the DAG.
    match gw
        .get_chain_status(&params.namespace, &params.tenant, &chain_id)
        .await
    {
        Ok(Some(chain_state)) => {
            if let Ok(dag) = gw
                .build_chain_dag(&chain_state.chain_name, Some(&chain_state), 0)
                .await
            {
                (StatusCode::OK, Json(dag)).into_response()
            } else {
                // Fallback to basic DAG from state if gateway method fails.
                let dag = build_dag_from_state(&chain_state);
                (StatusCode::OK, Json(dag)).into_response()
            }
        }
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(ErrorResponse {
                error: format!("chain not found: {chain_id}"),
            }),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: e.to_string(),
            }),
        )
            .into_response(),
    }
}

/// `GET /v1/chains/definitions/{name}/dag` -- get DAG visualization for a chain definition.
#[utoipa::path(
    get,
    path = "/v1/chains/definitions/{name}/dag",
    tag = "Chains",
    summary = "Get chain definition DAG",
    description = "Returns a config-only DAG representation of a chain definition for visualization (no running instance).",
    params(
        ("name" = String, Path, description = "Chain definition name"),
    ),
    responses(
        (status = 200, description = "Chain definition DAG", body = Object),
        (status = 404, description = "Chain definition not found", body = ErrorResponse),
    )
)]
pub async fn get_chain_definition_dag(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> impl IntoResponse {
    let gw = state.gateway.as_ref();

    match gw.build_chain_dag(&name, None, 0).await {
        Ok(dag) => (StatusCode::OK, Json(dag)).into_response(),
        Err(e) => {
            let msg = e.to_string();
            if msg.contains("not found") {
                (
                    StatusCode::NOT_FOUND,
                    Json(ErrorResponse {
                        error: format!("chain definition not found: {name}"),
                    }),
                )
                    .into_response()
            } else {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ErrorResponse { error: msg }),
                )
                    .into_response()
            }
        }
    }
}

/// Build a basic DAG from chain runtime state.
fn build_dag_from_state(state: &acteon_core::ChainState) -> DagResponse {
    use acteon_core::{DagEdge, DagNode};

    let mut nodes = Vec::new();
    let mut edges = Vec::new();

    for i in 0..state.total_steps {
        let result = state.step_results.get(i).and_then(|r| r.as_ref());
        let step_name = result.map_or_else(|| format!("step-{i}"), |r| r.step_name.clone());

        let status = if let Some(r) = result {
            Some(if r.success {
                "completed".to_string()
            } else {
                "failed".to_string()
            })
        } else if i == state.current_step
            && state.status == acteon_core::ChainStatus::WaitingSubChain
        {
            Some("waiting_sub_chain".to_string())
        } else if i == state.current_step && state.status == acteon_core::ChainStatus::Running {
            Some("running".to_string())
        } else {
            Some("pending".to_string())
        };

        let on_path = state.execution_path.contains(&step_name);

        let attempt = state.step_attempts.get(i).copied().filter(|&a| a > 0);

        nodes.push(DagNode {
            name: step_name.clone(),
            node_type: "step".into(),
            provider: None,
            action_type: None,
            sub_chain_name: None,
            status,
            child_chain_id: None,
            children: None,
            parallel_children: None,
            parallel_join: None,
            attempt,
            max_retries: None,
        });

        // Add edge to next step.
        if i + 1 < state.total_steps {
            let next_result = state.step_results.get(i + 1).and_then(|r| r.as_ref());
            let next_name =
                next_result.map_or_else(|| format!("step-{}", i + 1), |r| r.step_name.clone());
            edges.push(DagEdge {
                source: step_name,
                target: next_name,
                label: None,
                on_execution_path: on_path,
            });
        }
    }

    DagResponse {
        chain_name: state.chain_name.clone(),
        chain_id: Some(state.chain_id.clone()),
        status: Some(status_to_string(&state.status)),
        nodes,
        edges,
        execution_path: state.execution_path.clone(),
    }
}

// ---------------------------------------------------------------------------
// Chain definition CRUD
// ---------------------------------------------------------------------------

/// Summary of a chain definition for list responses.
#[derive(Debug, Serialize, ToSchema)]
#[allow(clippy::struct_excessive_bools)] // Independent capabilities in the API summary.
pub struct ChainDefinitionSummary {
    /// Chain name.
    pub name: String,
    /// Number of steps in the chain.
    pub steps_count: usize,
    /// Whether any step uses branching.
    pub has_branches: bool,
    /// Whether any step uses parallel execution.
    pub has_parallel: bool,
    /// Whether any step invokes a sub-chain.
    pub has_sub_chains: bool,
    /// Whether any step emits an Action through the full dispatch pipeline.
    pub has_dispatch: bool,
    /// Chain-level failure policy.
    pub on_failure: String,
    /// Optional timeout in seconds.
    pub timeout_seconds: Option<u64>,
}

/// Response for listing chain definitions.
#[derive(Debug, Serialize, ToSchema)]
pub struct ListChainDefinitionsResponse {
    /// List of chain definition summaries.
    pub definitions: Vec<ChainDefinitionSummary>,
}

/// Validation error response returned when a chain config is invalid.
#[derive(Debug, Serialize, ToSchema)]
pub struct ChainValidationErrorResponse {
    /// Human-readable error summary.
    pub error: String,
    /// Individual validation errors.
    pub details: Vec<String>,
}

/// Build a `StateKey` for a persisted chain definition.
fn chain_def_state_key(name: &str) -> StateKey {
    StateKey::new("_system", "_system", KeyKind::ChainDefinition, name)
}

/// Format a `ChainFailurePolicy` to a string.
fn format_failure_policy(policy: &acteon_core::ChainFailurePolicy) -> String {
    match policy {
        acteon_core::ChainFailurePolicy::Abort => "Abort".into(),
        acteon_core::ChainFailurePolicy::AbortNoDlq => "AbortNoDlq".into(),
    }
}

/// `GET /v1/chains/definitions` -- list chain definitions.
#[utoipa::path(
    get,
    path = "/v1/chains/definitions",
    tag = "Chains",
    summary = "List chain definitions",
    description = "Returns all registered chain definitions with summary information.",
    responses(
        (status = 200, description = "Chain definition list", body = ListChainDefinitionsResponse),
    )
)]
pub async fn list_definitions(State(state): State<AppState>) -> impl IntoResponse {
    let gw = state.gateway.as_ref();
    let configs = gw.chain_configs();

    let definitions: Vec<ChainDefinitionSummary> = configs
        .iter()
        .map(|config| ChainDefinitionSummary {
            name: config.name.clone(),
            steps_count: config.steps.len(),
            has_branches: config.steps.iter().any(|s| !s.branches.is_empty()),
            has_parallel: config
                .steps
                .iter()
                .any(|s| matches!(s.kind(), StepKind::Parallel(_))),
            has_sub_chains: config
                .steps
                .iter()
                .any(|s| matches!(s.kind(), StepKind::SubChain(_))),
            has_dispatch: config
                .steps
                .iter()
                .any(|s| matches!(s.kind(), StepKind::Dispatch(_))),
            on_failure: format_failure_policy(&config.on_failure),
            timeout_seconds: config.timeout_seconds,
        })
        .collect();

    (
        StatusCode::OK,
        Json(ListChainDefinitionsResponse { definitions }),
    )
        .into_response()
}

/// `GET /v1/chains/definitions/{name}` -- get a chain definition by name.
#[utoipa::path(
    get,
    path = "/v1/chains/definitions/{name}",
    tag = "Chains",
    summary = "Get chain definition",
    description = "Returns the full chain configuration for the given name.",
    params(
        ("name" = String, Path, description = "Chain definition name"),
    ),
    responses(
        (status = 200, description = "Chain definition", body = Object),
        (status = 404, description = "Chain definition not found", body = ErrorResponse),
    )
)]
pub async fn get_definition(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> impl IntoResponse {
    let gw = state.gateway.as_ref();

    match gw.chain_config(&name) {
        Some(config) => (StatusCode::OK, Json(serde_json::json!(config))).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(ErrorResponse {
                error: format!("chain definition not found: {name}"),
            }),
        )
            .into_response(),
    }
}

/// `PUT /v1/chains/definitions/{name}` -- create or update a chain definition.
#[utoipa::path(
    put,
    path = "/v1/chains/definitions/{name}",
    tag = "Chains",
    summary = "Create or update chain definition",
    description = "Creates or replaces a chain definition. Validates the config and the full chain graph before committing.",
    params(
        ("name" = String, Path, description = "Chain definition name"),
    ),
    request_body(content = Object, description = "Chain configuration"),
    responses(
        (status = 200, description = "Chain definition saved", body = Object),
        (status = 400, description = "Name mismatch", body = ErrorResponse),
        (status = 422, description = "Validation failed", body = ChainValidationErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    )
)]
pub async fn put_definition(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    Path(name): Path<String>,
    Json(config): Json<ChainConfig>,
) -> impl IntoResponse {
    if identity.role != crate::auth::role::Role::Admin {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!(ErrorResponse {
                error: "insufficient permissions: managing global chain definitions requires admin role".into(),
            })),
        )
            .into_response();
    }
    if config.name != name {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!(ErrorResponse {
                error: format!(
                    "path name '{}' does not match config name '{}'",
                    name, config.name
                ),
            })),
        )
            .into_response();
    }

    let gw = state.gateway.as_ref();

    if let Err(errors) = gw.set_chain_config(config.clone()) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!(ChainValidationErrorResponse {
                error: "chain definition validation failed".into(),
                details: errors,
            })),
        )
            .into_response();
    }

    // Persist to state store.
    let state_store = gw.state_store();
    let key = chain_def_state_key(&name);
    match serde_json::to_string(&config) {
        Ok(data) => {
            if let Err(e) = state_store.set(&key, &data, None).await {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!(ErrorResponse {
                        error: format!("failed to persist chain definition: {e}"),
                    })),
                )
                    .into_response();
            }
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!(ErrorResponse {
                    error: format!("serialization error: {e}"),
                })),
            )
                .into_response();
        }
    }

    (StatusCode::OK, Json(serde_json::json!(config))).into_response()
}

/// `DELETE /v1/chains/definitions/{name}` -- delete a chain definition.
#[utoipa::path(
    delete,
    path = "/v1/chains/definitions/{name}",
    tag = "Chains",
    summary = "Delete chain definition",
    description = "Removes a chain definition by name.",
    params(
        ("name" = String, Path, description = "Chain definition name"),
    ),
    responses(
        (status = 204, description = "Chain definition deleted"),
        (status = 404, description = "Chain definition not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    )
)]
pub async fn delete_definition(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    Path(name): Path<String>,
) -> impl IntoResponse {
    if identity.role != crate::auth::role::Role::Admin {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!(ErrorResponse {
                error: "insufficient permissions: managing global chain definitions requires admin role".into(),
            })),
        )
            .into_response();
    }
    let gw = state.gateway.as_ref();

    match gw.remove_chain_config(&name) {
        Err(graph_errors) => (
            StatusCode::CONFLICT,
            Json(ErrorResponse {
                error: format!(
                    "chain definition is still referenced: {}",
                    graph_errors.join("; ")
                ),
            }),
        )
            .into_response(),
        Ok(Some(_)) => {
            // Delete from state store.
            let state_store = gw.state_store();
            let key = chain_def_state_key(&name);
            if let Err(e) = state_store.delete(&key).await {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ErrorResponse {
                        error: format!("failed to delete chain definition from state store: {e}"),
                    }),
                )
                    .into_response();
            }
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(ErrorResponse {
                error: format!("chain definition not found: {name}"),
            }),
        )
            .into_response(),
    }
}

// ---------------------------------------------------------------------------
// Chain execution history (retry attempts)
// ---------------------------------------------------------------------------

/// Full execution history for a chain, including all retry attempts per step.
#[derive(Debug, Serialize, ToSchema)]
pub struct ChainHistoryResponse {
    /// Unique chain execution ID.
    pub chain_id: String,
    /// Name of the chain configuration.
    pub chain_name: String,
    /// Current status.
    pub status: String,
    /// Per-step execution history with retry attempts.
    pub steps: Vec<StepHistoryEntry>,
}

/// Execution history for a single chain step.
#[derive(Debug, Serialize, ToSchema)]
pub struct StepHistoryEntry {
    /// Step name.
    pub name: String,
    /// Step index (0-based).
    pub step_index: usize,
    /// Current attempt number (1-based).
    pub current_attempt: u32,
    /// Maximum retries from the step's retry policy (if configured).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_retries: Option<u32>,
    /// All recorded attempts for this step.
    pub attempts: Vec<StepAttemptResponse>,
}

/// A single execution attempt for a chain step.
#[derive(Debug, Serialize, ToSchema)]
pub struct StepAttemptResponse {
    /// 1-based attempt number.
    pub attempt: u32,
    /// When this attempt started.
    pub started_at: DateTime<Utc>,
    /// When this attempt finished.
    pub completed_at: DateTime<Utc>,
    /// Whether the attempt succeeded.
    pub success: bool,
    /// Wall-clock duration in milliseconds.
    pub duration_ms: u64,
    /// Error message (if failed).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `GET /v1/chains/{chain_id}/history` -- get per-step execution history with retry attempts.
#[utoipa::path(
    get,
    path = "/v1/chains/{chain_id}/history",
    tag = "Chains",
    summary = "Get chain execution history",
    description = "Returns per-step execution history including all retry attempts for a chain execution.",
    params(
        ("chain_id" = String, Path, description = "Chain execution ID"),
        ChainNamespaceParams,
    ),
    responses(
        (status = 200, description = "Chain history", body = ChainHistoryResponse),
        (status = 404, description = "Chain not found", body = ErrorResponse),
    )
)]
pub async fn get_chain_history(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    Path(chain_id): Path<String>,
    ScopedQuery(params): ScopedQuery<ChainNamespaceParams>,
) -> impl IntoResponse {
    if !identity.can_manage_scope(&params.tenant, &params.namespace) {
        return tenant_forbidden(&params.namespace, &params.tenant);
    }
    let gw = state.gateway.as_ref();

    match gw
        .get_chain_status(&params.namespace, &params.tenant, &chain_id)
        .await
    {
        Ok(Some(chain_state)) => {
            let chain_config = gw.execution_config(&chain_state).await.ok().flatten();

            let steps: Vec<StepHistoryEntry> = (0..chain_state.total_steps)
                .map(|i| {
                    let result = chain_state.step_results.get(i).and_then(|r| r.as_ref());
                    let step_name =
                        result.map_or_else(|| format!("step-{i}"), |r| r.step_name.clone());

                    let current_attempt = chain_state.step_attempts.get(i).copied().unwrap_or(0);
                    let max_retries = chain_config
                        .as_ref()
                        .and_then(|c| c.steps.get(i))
                        .and_then(|s| s.retry.as_ref())
                        .map(|r| r.max_retries);

                    let attempts: Vec<StepAttemptResponse> = chain_state
                        .step_history
                        .get(i)
                        .map(|history| {
                            history
                                .iter()
                                .map(|a| StepAttemptResponse {
                                    attempt: a.attempt,
                                    started_at: a.started_at,
                                    completed_at: a.completed_at,
                                    success: a.success,
                                    duration_ms: a.duration_ms,
                                    error: a.error.clone(),
                                })
                                .collect()
                        })
                        .unwrap_or_default();

                    StepHistoryEntry {
                        name: step_name,
                        step_index: i,
                        current_attempt,
                        max_retries,
                        attempts,
                    }
                })
                .collect();

            let resp = ChainHistoryResponse {
                chain_id: chain_state.chain_id,
                chain_name: chain_state.chain_name,
                status: status_to_string(&chain_state.status),
                steps,
            };
            (StatusCode::OK, Json(resp)).into_response()
        }
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(ErrorResponse {
                error: format!("chain not found: {chain_id}"),
            }),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: e.to_string(),
            }),
        )
            .into_response(),
    }
}

crate::auth::context::scoped_body!(ChainCancelRequest);
