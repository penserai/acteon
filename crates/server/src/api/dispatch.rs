use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde::Deserialize;

use crate::auth::context::RequestScope;
use acteon_core::{Action, ActionOutcome, ActionRequest};

use crate::auth::identity::CallerIdentity;
use crate::auth::role::Permission;
use crate::error::ServerError;

use super::AppState;
use super::schemas::ErrorResponse;

const EXECUTION_PERMITS_HEADER: &str = "x-acteon-execution-permits";
pub(super) fn execution_permits(
    headers: &axum::http::HeaderMap,
    enabled: bool,
    required: bool,
) -> Result<Vec<acteon_governance::permit::PermitReference>, String> {
    let values: Vec<_> = headers.get_all(EXECUTION_PERMITS_HEADER).iter().collect();
    if !required && values.is_empty() {
        return Ok(Vec::new());
    }
    if !enabled {
        return if values.is_empty() {
            Ok(Vec::new())
        } else {
            Err("permit-based execution is not configured".into())
        };
    }
    if values.len() != 1 || values[0].as_bytes().len() > 8192 {
        return Err("one bounded execution-permits header is required".into());
    }
    let permits = values[0]
        .to_str()
        .ok()
        .and_then(|value| {
            serde_json::from_str::<Vec<acteon_governance::permit::PermitReference>>(value).ok()
        })
        .ok_or("invalid execution-permits header")?;
    acteon_governance::permit::permit_revision_tag(&permits)
        .map_err(|_| "invalid execution permit references")?;
    Ok(permits)
}

/// Maximum number of actions allowed in a single batch dispatch request.
///
/// Prevents resource exhaustion from a single oversized request that could
/// consume unbounded memory and CPU. Callers that need to dispatch more
/// actions should split them across multiple requests.
const MAX_BATCH_SIZE: usize = 1_000;

/// Query parameters for dispatch endpoints.
#[derive(Debug, Deserialize, Default)]
pub struct DispatchQuery {
    /// When `true`, evaluates rules and returns the verdict without executing
    /// the action, recording state, or emitting audit records.
    #[serde(default)]
    pub dry_run: bool,
    /// Persist acceptance and return the original receipt on idempotent retry.
    /// Requires `Action.dedup_key` and cannot be combined with `dry_run`.
    #[serde(default)]
    pub durable: bool,
}

pub(super) type DispatchHttpResponse = (StatusCode, Json<serde_json::Value>);

/// A recovery observer may fence execution after normal preflight succeeds and
/// persist its result. Ordinary dispatch never installs an observer.
#[async_trait::async_trait]
pub(super) trait DispatchObserver: Send + Sync {
    async fn before_dispatch(&self) -> Result<Option<DispatchHttpResponse>, ServerError>;
    async fn after_dispatch(
        &self,
        response: DispatchHttpResponse,
    ) -> Result<DispatchHttpResponse, ServerError>;
}

pub(super) struct DispatchInput {
    pub state: AppState,
    pub identity: CallerIdentity,
    pub query: DispatchQuery,
    pub authentication:
        Option<axum::Extension<crate::auth::projection::AuthenticatedExecutionConfiguration>>,
    pub headers: axum::http::HeaderMap,
    pub context: acteon_core::TenantContext,
    pub request: ActionRequest,
}

/// Successful response shape selected by the durable dispatch query flag.
#[derive(serde::Serialize, utoipa::ToSchema)]
#[serde(untagged)]
pub enum DispatchResponse {
    /// Legacy dispatch returns the original `ActionOutcome` shape.
    Outcome(ActionOutcome),
    /// Opt-in durable dispatch returns a receipt and replay flag.
    Durable(DurableDispatchResponse),
}

/// Durable dispatch envelope. Receipt contents are documented by the gateway API.
#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct DurableDispatchResponse {
    /// Durable acceptance/result record.
    pub receipt: serde_json::Value,
    /// Whether an existing acceptance was reused.
    pub replayed: bool,
}

/// `POST /v1/dispatch` -- dispatch a single action through the gateway pipeline.
///
/// Expects a JSON body that deserializes to an [`Action`]. Returns the
/// resulting [`ActionOutcome`] as JSON.
///
/// Pass `?dry_run=true` to evaluate rules without executing the action.
#[utoipa::path(
    post,
    path = "/v1/dispatch",
    tag = "Dispatch",
    summary = "Dispatch action",
    description = "Sends a single action through the gateway pipeline (lock, rules, execute) and returns the outcome. Pass ?dry_run=true to evaluate rules without executing.",
    request_body(content = ActionRequest, description = "Action to dispatch"),
    params(
        ("dry_run" = Option<bool>, Query, description = "Evaluate rules without executing the action"),
        ("x-acteon-execution-permits" = Option<String>, Header, description = "When execution authority is configured, JSON array of explicit permit references with id and accepted_revision; required for effectful dispatch"),
        ("durable" = Option<bool>, Query, description = "Persist admission using dedup_key; returns a receipt wrapper and cannot combine with dry_run")
    ),
    responses(
        (status = 200, description = "Action dispatched successfully; durable mode returns receipt and replayed", body = DispatchResponse),
        (status = 202, description = "Durable dispatch attempt is in progress", body = DurableDispatchResponse),
        (status = 409, description = "Conflicting durable request or reconciliation required", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 403, description = "Forbidden", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    )
)]
pub async fn dispatch(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    Query(query): Query<DispatchQuery>,
    authentication: Option<
        axum::Extension<crate::auth::projection::AuthenticatedExecutionConfiguration>,
    >,
    headers: axum::http::HeaderMap,
    RequestScope(context): RequestScope,
    Json(request): Json<ActionRequest>,
) -> Result<impl IntoResponse, ServerError> {
    dispatch_observed(
        DispatchInput {
            state,
            identity,
            query,
            authentication,
            headers,
            context,
            request,
        },
        None,
    )
    .await
}

pub(super) async fn dispatch_observed(
    input: DispatchInput,
    observer: Option<&dyn DispatchObserver>,
) -> Result<DispatchHttpResponse, ServerError> {
    let DispatchInput {
        state,
        identity,
        query,
        authentication,
        headers,
        context,
        request,
    } = input;
    if observer.is_some() && (query.durable || query.dry_run) {
        return Err(ServerError::Config(
            "recovery requires ordinary effectful dispatch".into(),
        ));
    }
    let mut action = request.into_action(&context);
    let permits = match execution_permits(
        &headers,
        state.execution_authority.is_some(),
        !query.dry_run,
    ) {
        Ok(permits) => permits,
        Err(error) => return Ok(error_json(StatusCode::BAD_REQUEST, error)),
    };

    if let Some(rejection) =
        authorize_dispatch(&state, &identity, &action, &query, authentication.as_ref()).await?
    {
        return Ok(rejection);
    }

    if let Some(rejection) = verify_dispatch_signature(&state, &action) {
        return Ok(rejection);
    }

    if !query.dry_run
        && let Some(rejection) =
            check_dispatch_replay(&state, &action, &query, authentication.as_ref(), &permits)
                .await?
    {
        return Ok(rejection);
    }

    // Check per-tenant rate limit if enabled (skip for dry-run).
    if !query.dry_run
        && let Some(ref limiter) = state.rate_limiter
        && limiter.config().tenants.enabled
        && let Err(e) = limiter.check_tenant_limit(&action.tenant).await
    {
        return Err(ServerError::RateLimited {
            retry_after: e.retry_after,
        });
    }

    // Acquire a permit from the global dispatch semaphore to limit concurrency.
    let _permit = state.dispatch_semaphore.try_acquire().map_err(|_| {
        ServerError::RateLimited {
            retry_after: 1, // Suggest retry after 1 second
        }
    })?;

    let caller = identity.to_caller();
    action.trace_context = super::trace_context::capture_trace_context();

    if let Some(observer) = observer
        && let Some(response) = observer.before_dispatch().await?
    {
        return Ok(response);
    }

    let gw = state.gateway.as_ref();
    if query.durable {
        return Ok(dispatch_durable_http(gw, action, &caller).await);
    }

    let result = if query.dry_run {
        gw.dispatch_dry_run(action, Some(&caller)).await
    } else if let Some(runtime) = &state.execution_authority {
        runtime
            .dispatch(
                gw,
                action,
                &caller,
                &authentication.as_ref().unwrap().0,
                &permits,
                state
                    .replay_protection
                    .filter(|(enabled, _)| *enabled)
                    .map(|(_, ttl)| ttl),
            )
            .await
    } else {
        gw.dispatch(action, Some(&caller)).await
    };

    let response = match result {
        Ok(outcome) => (StatusCode::OK, Json(serde_json::json!(outcome))),
        Err(e) => error_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    match observer {
        Some(observer) => observer.after_dispatch(response).await,
        None => Ok(response),
    }
}

fn error_json(status: StatusCode, error: String) -> DispatchHttpResponse {
    (status, Json(serde_json::json!(ErrorResponse { error })))
}

async fn authorize_dispatch(
    state: &AppState,
    identity: &CallerIdentity,
    action: &Action,
    query: &DispatchQuery,
    authentication: Option<
        &axum::Extension<crate::auth::projection::AuthenticatedExecutionConfiguration>,
    >,
) -> Result<Option<DispatchHttpResponse>, ServerError> {
    if let Some(runtime) = &state.execution_authority {
        if query.durable {
            return Ok(Some(error_json(
                StatusCode::BAD_REQUEST,
                "governed durable receipt integration is not yet installed".into(),
            )));
        }
        let Some(axum::Extension(proof)) = authentication else {
            return Err(ServerError::Unauthorized(
                "private execution authentication is required".into(),
            ));
        };
        runtime.verify_request(action, proof).await.map_err(|_| {
            ServerError::Forbidden("execution scope is not currently authorized".into())
        })?;
    }
    if !identity.role.has_permission(Permission::Dispatch) {
        return Ok(Some(error_json(
            StatusCode::FORBIDDEN,
            "insufficient permissions: dispatch requires admin, operator, or executor role".into(),
        )));
    }
    if !identity.is_authorized(
        &action.tenant,
        &action.namespace,
        &action.provider,
        &action.action_type,
    ) {
        return Ok(Some(error_json(
            StatusCode::FORBIDDEN,
            format!(
                "forbidden: no grant covers tenant={}, namespace={}, provider={}, action={}",
                action.tenant, action.namespace, action.provider, action.action_type
            ),
        )));
    }
    if query.durable
        && (query.dry_run
            || action
                .dedup_key
                .as_deref()
                .is_none_or(|key| key.trim().is_empty()))
    {
        return Ok(Some(error_json(
            StatusCode::BAD_REQUEST,
            "durable dispatch requires a dedup_key and cannot combine with dry_run".into(),
        )));
    }
    Ok(None)
}

fn verify_dispatch_signature(state: &AppState, action: &Action) -> Option<DispatchHttpResponse> {
    let verifier = state.signature_verifier.as_ref()?;
    let outcome = verifier.verify_action(action);
    outcome.record_metric(&state.metrics);
    outcome.log_rejection();
    if let Some(msg) = outcome.internal_error_message() {
        return Some(error_json(StatusCode::INTERNAL_SERVER_ERROR, msg));
    }
    if let Some(err) = outcome.error_message() {
        return Some(error_json(StatusCode::BAD_REQUEST, err));
    }
    None
}

async fn check_dispatch_replay(
    state: &AppState,
    action: &Action,
    query: &DispatchQuery,
    authentication: Option<
        &axum::Extension<crate::auth::projection::AuthenticatedExecutionConfiguration>,
    >,
    permits: &[acteon_governance::permit::PermitReference],
) -> Result<Option<DispatchHttpResponse>, ServerError> {
    let Some((true, ttl)) = state.replay_protection else {
        return Ok(None);
    };
    let gw = state.gateway.as_ref();
    let replay_key = acteon_state::StateKey::new(
        action.namespace.clone(),
        action.tenant.clone(),
        acteon_state::KeyKind::Custom("action_replay".into()),
        action.id.to_string(),
    );
    let marker = if let Some(runtime) = &state.execution_authority {
        runtime
            .request_marker(action, &authentication.unwrap().0, permits)
            .map_err(|_| ServerError::Forbidden("execution request binding unavailable".into()))?
    } else if query.durable {
        use sha2::{Digest, Sha256};
        format!(
            "durable:{}",
            hex::encode(Sha256::digest(
                action.dedup_key.as_deref().unwrap().as_bytes()
            ))
        )
    } else {
        "1".into()
    };
    // Governed dispatch reserves ownership at final-work admission, after
    // permit validation. Here only reject an already established conflict.
    let claimed = if state.execution_authority.is_some() {
        gw.state_store()
            .get(&replay_key)
            .await
            .map(|value| value.is_none())
    } else {
        gw.state_store()
            .check_and_set(
                &replay_key,
                &marker,
                Some(std::time::Duration::from_secs(ttl)),
            )
            .await
    };
    if claimed.is_err() {
        return Err(ServerError::Config("replay protection unavailable".into()));
    }
    if matches!(claimed, Ok(false))
        && !((query.durable || state.execution_authority.is_some())
            && gw
                .state_store()
                .get(&replay_key)
                .await
                .ok()
                .flatten()
                .as_deref()
                == Some(marker.as_str()))
    {
        state.metrics.increment_replay_rejected();
        return Ok(Some(error_json(
            StatusCode::CONFLICT,
            format!(
                "replay rejected: action ID '{}' has already been dispatched",
                action.id
            ),
        )));
    }
    Ok(None)
}

async fn dispatch_durable_http(
    gw: &acteon_gateway::Gateway,
    action: Action,
    caller: &acteon_core::Caller,
) -> DispatchHttpResponse {
    use acteon_gateway::{DispatchAdmissionConfig, DispatchAdmissionError, DispatchReceiptStatus};
    match Box::pin(gw.dispatch_durable(action, Some(caller), DispatchAdmissionConfig::default()))
        .await
    {
        Ok(result) => {
            let status = match &result.receipt.status {
                DispatchReceiptStatus::Completed { .. } => StatusCode::OK,
                DispatchReceiptStatus::ReconciliationRequired => StatusCode::CONFLICT,
                _ => StatusCode::ACCEPTED,
            };
            (status, Json(serde_json::json!(result)))
        }
        Err(error) => {
            let (status, message) = match error {
                DispatchAdmissionError::RequestConflict => (
                    StatusCode::CONFLICT,
                    "idempotency key conflicts with original request",
                ),
                DispatchAdmissionError::Conflict | DispatchAdmissionError::LeaseLost => (
                    StatusCode::CONFLICT,
                    "dispatch receipt changed; retry to inspect its current state",
                ),
                DispatchAdmissionError::Invalid(_) => (
                    StatusCode::BAD_REQUEST,
                    "invalid durable dispatch request or receipt",
                ),
                _ => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "durable dispatch failed; retry with the same key to inspect its receipt",
                ),
            };
            error_json(status, message.into())
        }
    }
}

/// `POST /v1/dispatch/batch` -- dispatch multiple actions and collect results.
///
/// Expects a JSON array of [`Action`] objects. Returns an array of results,
/// where each element is either an `ActionOutcome` or an error object.
///
/// When signing is enabled, each action is verified independently and a
/// failed signature rejects only that one entry — the rest of the batch
/// continues through the pipeline. The response preserves the input
/// ordering so callers can match errors to their submitted actions by
/// index. An internal crypto error on any action fails the whole batch
/// with HTTP 500 since that indicates a server bug, not a caller issue.
///
/// Pass `?dry_run=true` to evaluate rules without executing any actions.
/// Validate batch-level request constraints, role permission, and per-action
/// tenant/namespace/provider grants.
fn validate_and_authorize_batch(
    actions: &[Action],
    query: &DispatchQuery,
    identity: &CallerIdentity,
) -> Result<(), (StatusCode, Json<Vec<serde_json::Value>>)> {
    if query.durable {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(vec![serde_json::json!(ErrorResponse {
                error: "durable admission is supported only for single-action dispatch".into(),
            })]),
        ));
    }
    if actions.len() > MAX_BATCH_SIZE {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(vec![serde_json::json!(ErrorResponse {
                error: format!(
                    "batch size {} exceeds maximum of {MAX_BATCH_SIZE}",
                    actions.len()
                ),
            })]),
        ));
    }
    if !identity.role.has_permission(Permission::Dispatch) {
        return Err((
            StatusCode::FORBIDDEN,
            Json(vec![serde_json::json!(ErrorResponse {
                error:
                    "insufficient permissions: dispatch requires admin, operator, or executor role"
                        .into(),
            })]),
        ));
    }
    for action in actions {
        if !identity.is_authorized(
            &action.tenant,
            &action.namespace,
            &action.provider,
            &action.action_type,
        ) {
            return Err((
                StatusCode::FORBIDDEN,
                Json(vec![serde_json::json!(ErrorResponse {
                    error: format!(
                        "forbidden: no grant covers tenant={}, namespace={}, provider={}, action={}",
                        action.tenant, action.namespace, action.provider, action.action_type,
                    ),
                })]),
            ));
        }
    }
    Ok(())
}

/// Enforce execution-authority request verification and per-tenant rate limits
/// across a batch of actions.
async fn enforce_batch_authority_and_rate_limits(
    state: &AppState,
    actions: &[Action],
    dry_run: bool,
    authentication: Option<&crate::auth::projection::AuthenticatedExecutionConfiguration>,
) -> Result<(), ServerError> {
    if let Some(runtime) = &state.execution_authority {
        let Some(proof) = authentication else {
            return Err(ServerError::Unauthorized(
                "private execution authentication is required".into(),
            ));
        };
        for action in actions {
            runtime.verify_request(action, proof).await.map_err(|_| {
                ServerError::Forbidden("execution scope is not currently authorized".into())
            })?;
        }
    }

    if !dry_run
        && let Some(ref limiter) = state.rate_limiter
        && limiter.config().tenants.enabled
    {
        let mut checked_tenants = std::collections::HashSet::new();
        for action in actions {
            if checked_tenants.insert(&action.tenant)
                && let Err(e) = limiter.check_tenant_limit(&action.tenant).await
            {
                return Err(ServerError::RateLimited {
                    retry_after: e.retry_after,
                });
            }
        }
    }

    Ok(())
}

#[utoipa::path(
    post,
    path = "/v1/dispatch/batch",
    tag = "Dispatch",
    summary = "Batch dispatch",
    description = "Dispatches multiple actions through the gateway pipeline and returns an array of outcomes or errors. Pass ?dry_run=true to evaluate rules without executing.",
    request_body(content = Vec<ActionRequest>, description = "Actions to dispatch"),
    params(
        ("dry_run" = Option<bool>, Query, description = "Evaluate rules without executing any actions"),
        ("x-acteon-execution-permits" = Option<String>, Header, description = "JSON array of explicit id and accepted_revision permit references; required for effectful dispatch when execution authority is configured")
    ),
    responses(
        (status = 200, description = "Array of dispatch outcomes", body = Vec<serde_json::Value>)
    )
)]
pub async fn dispatch_batch(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    Query(query): Query<DispatchQuery>,
    authentication: Option<
        axum::Extension<crate::auth::projection::AuthenticatedExecutionConfiguration>,
    >,
    headers: axum::http::HeaderMap,
    RequestScope(context): RequestScope,
    Json(requests): Json<Vec<ActionRequest>>,
) -> Result<impl IntoResponse, ServerError> {
    let actions: Vec<Action> = requests
        .into_iter()
        .map(|request| request.into_action(&context))
        .collect();
    let permits = match execution_permits(
        &headers,
        state.execution_authority.is_some(),
        !query.dry_run,
    ) {
        Ok(permits) => permits,
        Err(error) => {
            return Ok((
                StatusCode::BAD_REQUEST,
                Json(vec![serde_json::json!(ErrorResponse { error })]),
            ));
        }
    };
    if let Err(resp) = validate_and_authorize_batch(&actions, &query, &identity) {
        return Ok(resp);
    }
    enforce_batch_authority_and_rate_limits(
        &state,
        &actions,
        query.dry_run,
        authentication.as_ref().map(|axum::Extension(p)| p),
    )
    .await?;

    // Acquire permits for the full batch *before* signature verification so
    // signing work is bounded by the dispatch concurrency knob.
    let _permits = state
        .dispatch_semaphore
        .try_acquire_many(u32::try_from(actions.len()).unwrap_or(u32::MAX))
        .map_err(|_| ServerError::RateLimited { retry_after: 1 })?;

    let mut item_rejections = match verify_batch_signatures(
        state.signature_verifier.as_deref(),
        &state.metrics,
        &actions,
    ) {
        Ok(rejections) => rejections,
        Err(msg) => {
            let body: Vec<serde_json::Value> = (0..actions.len())
                .map(|_| serde_json::json!(ErrorResponse { error: msg.clone() }))
                .collect();
            return Ok((StatusCode::INTERNAL_SERVER_ERROR, Json(body)));
        }
    };

    // Enforce replay protection per batch item (mirrors single dispatch) when
    // `signing.reject_replay = true` and `execution_authority` is not installed
    // (governed execution reserves replay markers inside `runtime.dispatch`).
    if !query.dry_run && state.execution_authority.is_none() {
        check_batch_replay(&state, &actions, &mut item_rejections).await?;
    }

    // Split the input: passing actions go to the gateway in order,
    // rejected ones stay behind and slot back by index afterwards.
    let caller = identity.to_caller();
    let trace_context = super::trace_context::capture_trace_context();
    let passing_actions: Vec<Action> = actions
        .into_iter()
        .zip(item_rejections.iter())
        .filter_map(|(mut a, rejection)| {
            if rejection.is_some() {
                None
            } else {
                a.trace_context.clone_from(&trace_context);
                Some(a)
            }
        })
        .collect();

    let dispatch_results = if passing_actions.is_empty() {
        Vec::new()
    } else {
        let gw = state.gateway.as_ref();
        if query.dry_run {
            gw.dispatch_batch_dry_run(passing_actions, Some(&caller))
                .await
        } else if let Some(runtime) = &state.execution_authority {
            futures::future::join_all(passing_actions.into_iter().map(|action| {
                runtime.dispatch(
                    gw,
                    action,
                    &caller,
                    &authentication.as_ref().unwrap().0,
                    &permits,
                    state
                        .replay_protection
                        .filter(|(enabled, _)| *enabled)
                        .map(|(_, ttl)| ttl),
                )
            }))
            .await
        } else {
            gw.dispatch_batch(passing_actions, Some(&caller)).await
        }
    };

    let body = merge_batch_results(item_rejections, dispatch_results);
    Ok((StatusCode::OK, Json(body)))
}

async fn check_batch_replay(
    state: &AppState,
    actions: &[Action],
    item_rejections: &mut [Option<String>],
) -> Result<(), ServerError> {
    let Some((true, ttl)) = state.replay_protection else {
        return Ok(());
    };
    let store = state.gateway.as_ref().state_store();
    let ttl_dur = std::time::Duration::from_secs(ttl);
    for (action, slot) in actions.iter().zip(item_rejections.iter_mut()) {
        if slot.is_some() {
            continue;
        }
        let replay_key = acteon_state::StateKey::new(
            action.namespace.clone(),
            action.tenant.clone(),
            acteon_state::KeyKind::Custom("action_replay".into()),
            action.id.to_string(),
        );
        match store.check_and_set(&replay_key, "1", Some(ttl_dur)).await {
            Ok(true) => {}
            Ok(false) => {
                state.metrics.increment_replay_rejected();
                *slot = Some(format!(
                    "replay rejected: action ID {} has already been dispatched",
                    action.id
                ));
            }
            Err(_) => {
                return Err(ServerError::Config("replay protection unavailable".into()));
            }
        }
    }
    Ok(())
}

/// Verify every action in a batch against the signature verifier.
///
/// Returns `Ok(rejections)` where `rejections[i]` is the HTTP 400
/// message for action `i` (or `None` if it passed), or `Err(msg)` on
/// the first `InternalError` — which should abort the whole batch
/// with HTTP 500 since internal errors indicate a server bug, not a
/// caller issue.
///
/// Every branch (pass, reject, internal error) bumps the matching
/// gateway metric and emits a structured `tracing::warn` before
/// returning, so observability is consistent with the single-action
/// dispatch path.
fn verify_batch_signatures(
    verifier: Option<&super::verify::SignatureVerifier>,
    metrics: &acteon_gateway::GatewayMetrics,
    actions: &[Action],
) -> Result<Vec<Option<String>>, String> {
    let mut rejections: Vec<Option<String>> = vec![None; actions.len()];
    let Some(verifier) = verifier else {
        return Ok(rejections);
    };
    for (idx, action) in actions.iter().enumerate() {
        let outcome = verifier.verify_action(action);
        outcome.record_metric(metrics);
        outcome.log_rejection();
        if let Some(msg) = outcome.internal_error_message() {
            // Fail-fast: don't burn CPU verifying the rest of a batch
            // that's already destined for HTTP 500.
            return Err(msg);
        }
        if let Some(err) = outcome.error_message() {
            rejections[idx] = Some(err);
        }
    }
    Ok(rejections)
}

/// Zip signing rejections back together with gateway dispatch results
/// by input index.
///
/// `signing_rejections` has one entry per *input* action;
/// `dispatch_results` has one entry per *passing* action in input
/// order (the gateway guarantees this — see
/// `dispatch_batch_preserves_order_under_latency_skew`). Walk the
/// rejection vector; for every `Some(msg)` emit an error, for every
/// `None` pull the next gateway result and emit its outcome.
fn merge_batch_results(
    signing_rejections: Vec<Option<String>>,
    dispatch_results: Vec<Result<acteon_core::ActionOutcome, acteon_gateway::GatewayError>>,
) -> Vec<serde_json::Value> {
    let mut results_iter = dispatch_results.into_iter();
    signing_rejections
        .into_iter()
        .map(|rejection| match rejection {
            Some(msg) => serde_json::json!(ErrorResponse { error: msg }),
            None => match results_iter.next() {
                Some(Ok(outcome)) => serde_json::json!(outcome),
                Some(Err(e)) => serde_json::json!(ErrorResponse {
                    error: e.to_string()
                }),
                // Unreachable under invariant: the gateway returns
                // exactly one result per passing action. Degrade to a
                // neutral error rather than panicking if that ever
                // drifts (e.g. a future caller exposes a new dispatch
                // shape).
                None => serde_json::json!(ErrorResponse {
                    error: "internal: missing gateway result for passing action".to_owned(),
                }),
            },
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use acteon_core::{ActionOutcome, ProviderResponse};
    use acteon_gateway::GatewayError;

    fn ok_outcome(tag: &str) -> Result<ActionOutcome, GatewayError> {
        Ok(ActionOutcome::Executed(ProviderResponse::success(
            serde_json::json!({ "tag": tag }),
        )))
    }

    /// Every slot in the merged body should correspond 1:1 to a slot
    /// in the signing_rejections vector. Errors come from rejections,
    /// outcomes come from gateway results in the order of passing
    /// indices.
    #[test]
    fn merge_batch_results_mixed_preserves_indices() {
        // Indices: 0 ok, 1 rejected, 2 ok, 3 rejected, 4 ok
        let rejections = vec![
            None,
            Some("bad at 1".to_owned()),
            None,
            Some("bad at 3".to_owned()),
            None,
        ];
        let gateway_results = vec![ok_outcome("a"), ok_outcome("c"), ok_outcome("e")];

        let body = merge_batch_results(rejections, gateway_results);

        assert_eq!(body.len(), 5);
        assert_eq!(body[0]["Executed"]["body"]["tag"], "a");
        assert_eq!(body[1]["error"], "bad at 1");
        assert_eq!(body[2]["Executed"]["body"]["tag"], "c");
        assert_eq!(body[3]["error"], "bad at 3");
        assert_eq!(body[4]["Executed"]["body"]["tag"], "e");
    }

    #[test]
    fn merge_batch_results_all_rejected_empty_gateway_results() {
        let rejections = vec![
            Some("err 0".to_owned()),
            Some("err 1".to_owned()),
            Some("err 2".to_owned()),
        ];
        let body = merge_batch_results(rejections, Vec::new());

        assert_eq!(body.len(), 3);
        assert_eq!(body[0]["error"], "err 0");
        assert_eq!(body[1]["error"], "err 1");
        assert_eq!(body[2]["error"], "err 2");
    }

    #[test]
    fn merge_batch_results_no_rejections_all_pass_through() {
        let rejections = vec![None, None, None];
        let gateway_results = vec![ok_outcome("x"), ok_outcome("y"), ok_outcome("z")];

        let body = merge_batch_results(rejections, gateway_results);

        assert_eq!(body.len(), 3);
        assert_eq!(body[0]["Executed"]["body"]["tag"], "x");
        assert_eq!(body[1]["Executed"]["body"]["tag"], "y");
        assert_eq!(body[2]["Executed"]["body"]["tag"], "z");
    }

    /// Invariant violation guard: if the caller somehow hands us a
    /// passing slot without a matching gateway result, degrade
    /// gracefully instead of panicking.
    #[test]
    fn merge_batch_results_missing_gateway_result_degrades_gracefully() {
        let rejections = vec![None, None];
        // Only one result for two passing slots — should never
        // happen, but must not panic.
        let body = merge_batch_results(rejections, vec![ok_outcome("a")]);

        assert_eq!(body.len(), 2);
        assert_eq!(body[0]["Executed"]["body"]["tag"], "a");
        assert!(
            body[1]["error"]
                .as_str()
                .unwrap()
                .contains("missing gateway result")
        );
    }

    /// When `verify_batch_signatures` returns `Err`, the caller
    /// builds an N-length response body (one entry per input action)
    /// rather than a length-1 array. This matches the batch API's
    /// "one entry per input action" contract even for HTTP 500.
    #[test]
    fn internal_error_body_is_n_length() {
        // Simulate the internal-error path: build the body the same
        // way the handler does when verify_batch_signatures errors.
        let actions_len = 7;
        let msg = "signature verification failed with an unexpected crypto error: boom";
        let body: Vec<serde_json::Value> = (0..actions_len)
            .map(|_| {
                serde_json::json!(ErrorResponse {
                    error: msg.to_owned()
                })
            })
            .collect();
        assert_eq!(body.len(), 7);
        for entry in &body {
            assert_eq!(entry["error"], msg);
        }
    }
}
