use super::{
    AppState, CallerIdentity, CreateRecurringRequest, DateTime, Deserialize, ErrorResponse,
    IntoResponse, Json, Path, RecurringDetailResponse, RecurringLifecycleRequest, ScopedJson,
    Serialize, State, StatusCode, ToSchema, UpdateRecurringRequest, Utc, build_audit_record,
    error_response, index_pending, load_recurring, next_occurrence, occurrences_between,
    outcome_category, recurring_to_detail, remove_pending, save_recurring, tenant_forbidden,
    validate_cron_expr, validate_timezone,
};

/// `POST /v1/recurring/{id}/pause` -- pause a recurring action.
#[utoipa::path(
    post,
    path = "/v1/recurring/{id}/pause",
    tag = "Recurring Actions",
    summary = "Pause a recurring action",
    description = "Pauses a recurring action, removing it from the timeout index.",
    params(("id" = String, Path, description = "Recurring action ID")),
    request_body(content = RecurringLifecycleRequest, description = "Namespace and tenant"),
    responses(
        (status = 200, description = "Recurring action paused", body = RecurringDetailResponse),
        (status = 404, description = "Not found", body = ErrorResponse),
        (status = 409, description = "Already paused", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    )
)]
pub async fn pause_recurring(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    Path(id): Path<String>,
    ScopedJson(req): ScopedJson<RecurringLifecycleRequest>,
) -> impl IntoResponse {
    if !identity.can_manage_scope(&req.tenant, &req.namespace) {
        return tenant_forbidden(&req.namespace, &req.tenant);
    }
    let gw = state.gateway.as_ref();
    let state_store = gw.state_store();
    let enc = gw.payload_encryptor();

    let mut action =
        match load_recurring(state_store.as_ref(), &req.namespace, &req.tenant, &id, enc).await {
            Ok(Some(r)) => r,
            Ok(None) => {
                return (
                    StatusCode::NOT_FOUND,
                    Json(serde_json::json!(ErrorResponse {
                        error: format!("recurring action not found: {id}"),
                    })),
                )
                    .into_response();
            }
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!(ErrorResponse { error: e })),
                )
                    .into_response();
            }
        };

    if !action.enabled {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!(ErrorResponse {
                error: "recurring action is already paused".to_owned(),
            })),
        )
            .into_response();
    }

    action.enabled = false;
    action.next_execution_at = None;
    action.updated_at = Utc::now();

    if let Err(e) = save_recurring(state_store.as_ref(), &action, enc).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!(ErrorResponse { error: e })),
        )
            .into_response();
    }

    // Remove from timeout index.
    let _ = remove_pending(
        state_store.as_ref(),
        &action.namespace,
        &action.tenant,
        &action.id,
    )
    .await;

    // Record audit event.
    if let Some(audit) = &state.audit {
        let record = build_audit_record(&action, "pause", &identity.id);
        if let Err(e) = audit.record(record).await {
            tracing::warn!(error = %e, "audit recording failed");
        }
    }

    (
        StatusCode::OK,
        Json(serde_json::json!(recurring_to_detail(&action))),
    )
        .into_response()
}

/// `POST /v1/recurring/{id}/resume` -- resume a paused recurring action.
#[utoipa::path(
    post,
    path = "/v1/recurring/{id}/resume",
    tag = "Recurring Actions",
    summary = "Resume a paused recurring action",
    description = "Resumes a paused recurring action, recalculating the next execution time and re-indexing in the timeout store.",
    params(("id" = String, Path, description = "Recurring action ID")),
    request_body(content = RecurringLifecycleRequest, description = "Namespace and tenant"),
    responses(
        (status = 200, description = "Recurring action resumed", body = RecurringDetailResponse),
        (status = 404, description = "Not found", body = ErrorResponse),
        (status = 409, description = "Already active", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    )
)]
pub async fn resume_recurring(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    Path(id): Path<String>,
    ScopedJson(req): ScopedJson<RecurringLifecycleRequest>,
) -> impl IntoResponse {
    if !identity.can_manage_scope(&req.tenant, &req.namespace) {
        return tenant_forbidden(&req.namespace, &req.tenant);
    }
    let gw = state.gateway.as_ref();
    let state_store = gw.state_store();
    let enc = gw.payload_encryptor();

    let mut action =
        match load_recurring(state_store.as_ref(), &req.namespace, &req.tenant, &id, enc).await {
            Ok(Some(r)) => r,
            Ok(None) => {
                return (
                    StatusCode::NOT_FOUND,
                    Json(serde_json::json!(ErrorResponse {
                        error: format!("recurring action not found: {id}"),
                    })),
                )
                    .into_response();
            }
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!(ErrorResponse { error: e })),
                )
                    .into_response();
            }
        };

    if action.enabled {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!(ErrorResponse {
                error: "recurring action is already active".to_owned(),
            })),
        )
            .into_response();
    }

    // Recalculate next execution.
    let cron = match validate_cron_expr(&action.cron_expr) {
        Ok(c) => c,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!(ErrorResponse {
                    error: format!("stored cron expression is invalid: {e}"),
                })),
            )
                .into_response();
        }
    };
    let tz = match validate_timezone(&action.timezone) {
        Ok(t) => t,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!(ErrorResponse {
                    error: format!("stored timezone is invalid: {e}"),
                })),
            )
                .into_response();
        }
    };

    let now = Utc::now();
    action.enabled = true;
    action.next_execution_at = next_occurrence(&cron, tz, &now);
    action.updated_at = now;

    if let Err(e) = save_recurring(state_store.as_ref(), &action, enc).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!(ErrorResponse { error: e })),
        )
            .into_response();
    }

    // Re-index in timeout store.
    if let Err(e) = index_pending(state_store.as_ref(), &action).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!(ErrorResponse { error: e })),
        )
            .into_response();
    }

    // Record audit event.
    if let Some(audit) = &state.audit {
        let record = build_audit_record(&action, "resume", &identity.id);
        if let Err(e) = audit.record(record).await {
            tracing::warn!(error = %e, "audit recording failed");
        }
    }

    (
        StatusCode::OK,
        Json(serde_json::json!(recurring_to_detail(&action))),
    )
        .into_response()
}

/// Request body for backfilling missed occurrences of a recurring action.
#[derive(Debug, Deserialize, ToSchema)]
pub struct BackfillRequest {
    /// Namespace.
    #[schema(ignore)]
    pub namespace: String,
    /// Tenant.
    #[schema(ignore)]
    pub tenant: String,
    /// Start of the backfill window (inclusive).
    pub start: DateTime<Utc>,
    /// End of the backfill window (inclusive).
    pub end: DateTime<Utc>,
    /// Maximum occurrences to dispatch (default 100, max 500).
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Outcome of one backfilled occurrence.
#[derive(Debug, Serialize, ToSchema)]
pub struct BackfillOccurrenceResult {
    /// The cron occurrence that was backfilled.
    pub occurrence: DateTime<Utc>,
    /// Dispatch outcome category (e.g. `"executed"`, `"deduplicated"`,
    /// `"chain"`).
    pub outcome: String,
    /// Error message when the dispatch failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Response for a backfill run.
#[derive(Debug, Serialize, ToSchema)]
pub struct BackfillResponse {
    /// Recurring action ID.
    pub id: String,
    /// Occurrences found in the window (after the cap).
    pub occurrences: usize,
    /// Occurrences successfully dispatched.
    pub dispatched: usize,
    /// Per-occurrence results, in chronological order.
    pub results: Vec<BackfillOccurrenceResult>,
}

/// `POST /v1/recurring/{id}/backfill` -- dispatch missed occurrences.
///
/// Computes every cron occurrence of the recurring action inside
/// `[start, end]` (capped) and dispatches one action per occurrence through
/// the normal gateway pipeline. The template's `dedup_key` (with its
/// `{{execution_time}}` placeholder) makes backfills idempotent: re-running
/// the same window deduplicates already-dispatched occurrences.
#[utoipa::path(
    post,
    path = "/v1/recurring/{id}/backfill",
    tag = "Recurring Actions",
    summary = "Backfill missed occurrences",
    params(("id" = String, Path, description = "Recurring action ID")),
    request_body = BackfillRequest,
    responses(
        (status = 200, description = "Backfill results", body = BackfillResponse),
        (status = 400, description = "Invalid window", body = ErrorResponse),
        (status = 404, description = "Recurring action not found", body = ErrorResponse),
    )
)]
pub async fn backfill_recurring(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    Path(id): Path<String>,
    ScopedJson(req): ScopedJson<BackfillRequest>,
) -> impl IntoResponse {
    if !identity.can_manage_scope(&req.tenant, &req.namespace) {
        return tenant_forbidden(&req.namespace, &req.tenant);
    }
    if req.start > req.end {
        return error_response(StatusCode::BAD_REQUEST, "start must be <= end");
    }
    let limit = req.limit.unwrap_or(100).clamp(1, 500);

    let gw = state.gateway.as_ref();
    let state_store = gw.state_store();
    let enc = gw.payload_encryptor();

    let recurring =
        match load_recurring(state_store.as_ref(), &req.namespace, &req.tenant, &id, enc).await {
            Ok(Some(recurring)) => recurring,
            Ok(None) => {
                return error_response(
                    StatusCode::NOT_FOUND,
                    &format!("recurring action not found: {id}"),
                );
            }
            Err(e) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, &e),
        };

    // Enforce provider/action-type authorization and signing policy on backfill.
    if !identity.is_authorized(
        &req.tenant,
        &req.namespace,
        &recurring.action_template.provider,
        &recurring.action_template.action_type,
    ) {
        return error_response(
            StatusCode::FORBIDDEN,
            &format!(
                "forbidden: no grant covers provider={}, action={}",
                recurring.action_template.provider, recurring.action_template.action_type
            ),
        );
    }
    if state
        .signature_verifier
        .as_ref()
        .is_some_and(|v| v.reject_unsigned())
    {
        return error_response(
            StatusCode::BAD_REQUEST,
            "cannot backfill unsigned actions while signing.reject_unsigned is enabled",
        );
    }

    // Backfill dispatches occurrences concurrently with whatever is already
    // running, which is exactly what a non-default overlap policy exists to
    // prevent — and backfill-spawned executions are invisible to the next
    // scheduled occurrence's overlap check. Refuse the combination.
    if recurring.overlap_policy != acteon_core::OverlapPolicy::AllowAll {
        return error_response(
            StatusCode::BAD_REQUEST,
            "backfill is not supported for recurring actions with an overlap policy \
             other than allow_all",
        );
    }

    let cron = match validate_cron_expr(&recurring.cron_expr) {
        Ok(cron) => cron,
        Err(e) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };
    let tz = match validate_timezone(&recurring.timezone) {
        Ok(tz) => tz,
        Err(e) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };

    let occurrences =
        compute_backfill_occurrences(&recurring, &cron, tz, req.start, req.end, limit);
    let caller = identity.to_caller();
    let (dispatched, results) = run_backfill_occurrences(
        &state,
        &req.namespace,
        &req.tenant,
        &recurring,
        &occurrences,
        &caller,
    )
    .await;

    // Count backfilled occurrences as executions.
    if dispatched > 0 {
        let mut recurring = recurring;
        recurring.execution_count += dispatched as u64;
        recurring.updated_at = Utc::now();
        if let Err(e) = save_recurring(state_store.as_ref(), &recurring, enc).await {
            tracing::warn!(error = %e, "failed to persist backfill execution count");
        }
    }

    (
        StatusCode::OK,
        Json(serde_json::json!(BackfillResponse {
            id,
            occurrences: occurrences.len(),
            dispatched,
            results,
        })),
    )
        .into_response()
}

fn compute_backfill_occurrences(
    recurring: &acteon_core::RecurringAction,
    cron: &croner::Cron,
    tz: chrono_tz::Tz,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    limit: usize,
) -> Vec<DateTime<Utc>> {
    let mut effective_limit = limit;
    if let Some(max_exec) = recurring.max_executions {
        let remaining = usize::try_from(max_exec.saturating_sub(recurring.execution_count))
            .unwrap_or(usize::MAX);
        effective_limit = effective_limit.min(remaining);
    }
    let effective_end = recurring.ends_at.map_or(end, |ends_at| end.min(ends_at));

    if effective_limit == 0 || start > effective_end {
        Vec::new()
    } else {
        occurrences_between(cron, tz, &start, &effective_end, effective_limit)
    }
}

async fn run_backfill_occurrences(
    state: &AppState,
    namespace: &str,
    tenant: &str,
    recurring: &acteon_core::RecurringAction,
    occurrences: &[DateTime<Utc>],
    caller: &acteon_core::Caller,
) -> (usize, Vec<BackfillOccurrenceResult>) {
    let gw = state.gateway.as_ref();
    let mut results = Vec::with_capacity(occurrences.len());
    let mut dispatched = 0usize;

    for occurrence in occurrences {
        if let Some(ref limiter) = state.rate_limiter
            && limiter.config().tenants.enabled
            && limiter.check_tenant_limit(tenant).await.is_err()
        {
            results.push(BackfillOccurrenceResult {
                occurrence: *occurrence,
                outcome: "rate_limited".to_owned(),
                error: Some("tenant rate limit exceeded".to_owned()),
            });
            continue;
        }
        let Ok(_permit) = state.dispatch_semaphore.try_acquire() else {
            results.push(BackfillOccurrenceResult {
                occurrence: *occurrence,
                outcome: "rate_limited".to_owned(),
                error: Some("dispatch concurrency limit exceeded".to_owned()),
            });
            continue;
        };
        let (ok, result) =
            dispatch_backfill_occurrence(gw, namespace, tenant, recurring, *occurrence, caller)
                .await;
        if ok {
            dispatched += 1;
        }
        results.push(result);
    }

    (dispatched, results)
}

async fn dispatch_backfill_occurrence(
    gw: &acteon_gateway::Gateway,
    namespace: &str,
    tenant: &str,
    recurring: &acteon_core::RecurringAction,
    occurrence: chrono::DateTime<Utc>,
    caller: &acteon_core::Caller,
) -> (bool, BackfillOccurrenceResult) {
    let mut payload = recurring.action_template.payload.clone();
    if let Some(obj) = payload.as_object_mut() {
        // Stamp the occurrence so providers can distinguish backfills.
        // Do not inject `_recurring_dispatch` quota exemption on manual
        // caller-triggered backfills so tenant quotas remain enforced.
        obj.insert(
            "_backfill_occurrence".to_owned(),
            serde_json::Value::String(occurrence.to_rfc3339()),
        );
    }
    let mut action = acteon_core::Action::new(
        namespace,
        tenant,
        recurring.action_template.provider.as_str(),
        recurring.action_template.action_type.as_str(),
        payload,
    );
    // The shared dedup-key resolver makes the backfill idempotent per
    // occurrence — including against occurrences the live scheduler
    // already fired with the same key.
    action.dedup_key = recurring
        .action_template
        .resolve_dedup_key(&recurring.id, &occurrence);

    match gw.dispatch(action, Some(caller)).await {
        Ok(outcome) => (
            true,
            BackfillOccurrenceResult {
                occurrence,
                outcome: outcome_category(&outcome).to_owned(),
                error: None,
            },
        ),
        Err(e) => (
            false,
            BackfillOccurrenceResult {
                occurrence,
                outcome: "failed".to_owned(),
                error: Some(e.public_message()),
            },
        ),
    }
}

crate::auth::context::scoped_body!(
    BackfillRequest,
    CreateRecurringRequest,
    RecurringLifecycleRequest,
    UpdateRecurringRequest
);
