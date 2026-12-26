use super::{
    AppState, CallerIdentity, CreateRecurringRequest, CreateRecurringResponse,
    DEFAULT_MIN_INTERVAL_SECONDS, ErrorResponse, IntoResponse, Json, KeyKind, ListRecurringParams,
    ListRecurringResponse, Path, RecurringAction, RecurringActionTemplate, RecurringDetailResponse,
    RecurringNamespaceParams, RecurringSummary, ScopedJson, ScopedQuery, State, StatusCode,
    UpdateRecurringRequest, Utc, build_audit_record, error_response, index_pending, load_recurring,
    next_occurrence, recurring_to_detail, recurring_to_summary, remove_pending, save_recurring,
    tenant_forbidden, validate_cron_expr, validate_cron_input, validate_min_interval,
    validate_timezone,
};

/// `POST /v1/recurring` -- create a recurring action.
#[utoipa::path(
    post,
    path = "/v1/recurring",
    tag = "Recurring Actions",
    summary = "Create a recurring action",
    description = "Creates a new cron-scheduled recurring action. Validates the cron expression and timezone, computes the first execution time, and stores it.",
    request_body(content = CreateRecurringRequest, description = "Recurring action definition"),
    responses(
        (status = 201, description = "Recurring action created", body = CreateRecurringResponse),
        (status = 400, description = "Validation error", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    )
)]
pub async fn create_recurring(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    ScopedJson(req): ScopedJson<CreateRecurringRequest>,
) -> impl IntoResponse {
    if !identity.can_manage_scope(&req.tenant, &req.namespace) {
        return tenant_forbidden(&req.namespace, &req.tenant);
    }
    if !identity.is_authorized(&req.tenant, &req.namespace, &req.provider, &req.action_type) {
        return error_response(
            StatusCode::FORBIDDEN,
            &format!(
                "forbidden: no grant covers provider={}, action={}",
                req.provider, req.action_type
            ),
        );
    }

    // Validate cron, timezone, and minimum interval.
    let validated = match validate_cron_input(&req.cron_expression, req.timezone.as_deref()) {
        Ok(v) => v,
        Err(resp) => return *resp,
    };

    let now = Utc::now();
    let first_execution = next_occurrence(&validated.cron, validated.tz, &now);
    let id = uuid::Uuid::new_v4().to_string();

    let recurring = RecurringAction {
        id: id.clone(),
        namespace: req.namespace.clone(),
        tenant: req.tenant.clone(),
        cron_expr: req.cron_expression,
        timezone: validated.tz_str,
        enabled: true,
        action_template: RecurringActionTemplate {
            provider: req.provider,
            action_type: req.action_type,
            payload: req.payload,
            metadata: req.metadata,
            dedup_key: req.dedup_key,
        },
        created_at: now,
        updated_at: now,
        last_executed_at: None,
        next_execution_at: first_execution,
        ends_at: req.end_date,
        max_executions: req.max_executions,
        execution_count: 0,
        description: req.description.or(req.name.clone()),
        labels: req.labels,
        overlap_policy: req.overlap_policy.unwrap_or_default(),
        last_execution_id: None,
    };

    if let Err(resp) = persist_new_recurring(&state, &recurring, first_execution).await {
        return *resp;
    }

    // Record audit event.
    if let Some(audit) = &state.audit {
        let record = build_audit_record(&recurring, "create", &identity.id);
        if let Err(e) = audit.record(record).await {
            tracing::warn!(error = %e, "audit recording failed");
        }
    }

    (
        StatusCode::CREATED,
        Json(serde_json::json!(CreateRecurringResponse {
            id,
            name: req.name,
            next_execution_at: first_execution,
            status: "active".to_owned(),
        })),
    )
        .into_response()
}

async fn persist_new_recurring(
    state: &AppState,
    recurring: &RecurringAction,
    first_execution: Option<chrono::DateTime<Utc>>,
) -> Result<(), Box<axum::response::Response>> {
    let gw = state.gateway.as_ref();
    let state_store = gw.state_store();
    let enc = gw.payload_encryptor();

    let json = serde_json::to_string(recurring).map_err(|e| {
        Box::new(error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("serialization failed: {e}"),
        ))
    })?;
    let encoded = if let Some(e) = enc {
        e.encrypt_str(&json).map_err(|err| {
            Box::new(error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("encryption failed: {err}"),
            ))
        })?
    } else {
        json
    };

    // Atomically enforce per-tenant limit, persist definition, and index pending.
    let max_actions = state.config.background.max_recurring_actions_per_tenant;
    let next_ms = first_execution.map(|dt| dt.timestamp_millis());
    match acteon_state::create_recurring_atomic(
        state_store.as_ref(),
        &recurring.namespace,
        &recurring.tenant,
        &recurring.id,
        &encoded,
        next_ms,
        max_actions,
    )
    .await
    {
        Ok(acteon_state::CreateRecurringOutcome::Created) => Ok(()),
        Ok(acteon_state::CreateRecurringOutcome::LimitReached) => Err(Box::new(error_response(
            StatusCode::TOO_MANY_REQUESTS,
            &format!("recurring action limit reached for tenant ({max_actions})"),
        ))),
        Ok(acteon_state::CreateRecurringOutcome::Conflict) => Err(Box::new(error_response(
            StatusCode::CONFLICT,
            "concurrent recurring action mutation; retry request",
        ))),
        Err(e) => Err(Box::new(error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("failed to persist recurring action: {e}"),
        ))),
    }
}

/// `GET /v1/recurring` -- list recurring actions.
#[utoipa::path(
    get,
    path = "/v1/recurring",
    tag = "Recurring Actions",
    summary = "List recurring actions",
    description = "Returns one bounded page of recurring actions in the authenticated scope, optionally filtered by status. Follow `next_cursor` even on empty pages, preserving filters, limit, and offset.",
    params(ListRecurringParams),
    responses(
        (status = 200, description = "Recurring action list", body = ListRecurringResponse),
        (status = 400, description = "Invalid pagination query", body = ErrorResponse),
        (status = 403, description = "Scope access denied", body = ErrorResponse),
        (status = 503, description = "Discovery unavailable", body = ErrorResponse),
    )
)]
pub async fn list_recurring(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    ScopedQuery(params): ScopedQuery<ListRecurringParams>,
) -> impl IntoResponse {
    if !identity.can_manage_scope(&params.tenant, &params.namespace) {
        return tenant_forbidden(&params.namespace, &params.tenant);
    }
    let gw = state.gateway.as_ref();
    let state_store = gw.state_store();
    let enc = gw.payload_encryptor();
    let status_filter = params.status.as_deref();

    let page = match crate::api::catalog_page::scoped_page(
        state_store.as_ref(),
        &identity,
        crate::api::catalog_page::CatalogQuery {
            kind: KeyKind::RecurringAction,
            limit: params.limit,
            offset: params.offset,
            cursor: params.cursor.as_deref(),
            filters: serde_json::json!([params.status]),
        },
        |key, value| {
            // Transient worker claim leases share KeyKind::RecurringAction;
            // skip them cleanly without surfacing a 503.
            if acteon_state::is_recurring_claim_key(key) {
                return Ok(None);
            }
            let data = if let Some(e) = enc {
                e.decrypt_str(value).map_err(|err| {
                    acteon_state::StateError::Backend(format!(
                        "failed to decrypt recurring action: {err}"
                    ))
                })?
            } else {
                value.to_owned()
            };
            let rec: RecurringAction = serde_json::from_str(&data)
                .map_err(|err| acteon_state::StateError::Serialization(err.to_string()))?;
            Ok(Some(rec))
        },
        |opt| {
            opt.as_ref().is_some_and(|rec| match status_filter {
                Some("active") => rec.enabled,
                Some("paused") => !rec.enabled,
                _ => true,
            })
        },
    )
    .await
    {
        Ok(page) => page,
        Err(response) => return response,
    };

    let recurring_actions: Vec<RecurringSummary> = page
        .entries
        .iter()
        .flatten()
        .map(recurring_to_summary)
        .collect();
    let count = recurring_actions.len();
    (
        StatusCode::OK,
        Json(ListRecurringResponse {
            recurring_actions,
            count,
            next_cursor: page.next_cursor,
            examined: page.examined,
            index_migration: page.index_migration,
        }),
    )
        .into_response()
}

/// `GET /v1/recurring/{id}` -- get recurring action details.
#[utoipa::path(
    get,
    path = "/v1/recurring/{id}",
    tag = "Recurring Actions",
    summary = "Get recurring action details",
    description = "Returns the full details of a recurring action.",
    params(
        ("id" = String, Path, description = "Recurring action ID"),
        RecurringNamespaceParams,
    ),
    responses(
        (status = 200, description = "Recurring action details", body = RecurringDetailResponse),
        (status = 404, description = "Not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    )
)]
pub async fn get_recurring(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    Path(id): Path<String>,
    ScopedQuery(params): ScopedQuery<RecurringNamespaceParams>,
) -> impl IntoResponse {
    if !identity.can_manage_scope(&params.tenant, &params.namespace) {
        return tenant_forbidden(&params.namespace, &params.tenant);
    }
    let gw = state.gateway.as_ref();
    let state_store = gw.state_store();
    let enc = gw.payload_encryptor();

    match load_recurring(
        state_store.as_ref(),
        &params.namespace,
        &params.tenant,
        &id,
        enc,
    )
    .await
    {
        Ok(Some(rec)) => (
            StatusCode::OK,
            Json(serde_json::json!(recurring_to_detail(&rec))),
        )
            .into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!(ErrorResponse {
                error: format!("recurring action not found: {id}"),
            })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!(ErrorResponse { error: e })),
        )
            .into_response(),
    }
}

/// Apply patch fields from `req` onto `rec`, validating any updated cron
/// expression or timezone and recalculating `next_execution_at` when active.
/// Returns `Ok(cron_changed)` or `Err(validation_error)`.
fn apply_recurring_updates(
    rec: &mut RecurringAction,
    req: UpdateRecurringRequest,
) -> Result<bool, String> {
    let mut cron_changed = false;

    if let Some(name) = req.name {
        rec.description = Some(name);
    }
    if let Some(desc) = req.description {
        rec.description = Some(desc);
    }
    if let Some(payload) = req.payload {
        rec.action_template.payload = payload;
    }
    if let Some(metadata) = req.metadata {
        rec.action_template.metadata = metadata;
    }
    if let Some(cron_expr) = req.cron_expression {
        validate_cron_expr(&cron_expr).map_err(|e| e.to_string())?;
        rec.cron_expr = cron_expr;
        cron_changed = true;
    }
    if let Some(tz) = req.timezone {
        validate_timezone(&tz).map_err(|e| e.to_string())?;
        rec.timezone = tz;
        cron_changed = true;
    }
    if let Some(end_date) = req.end_date {
        rec.ends_at = Some(end_date);
    }
    if let Some(max) = req.max_executions {
        rec.max_executions = Some(max);
    }
    if let Some(dedup_key) = req.dedup_key {
        rec.action_template.dedup_key = Some(dedup_key);
    }
    if let Some(labels) = req.labels {
        rec.labels = labels;
    }

    if cron_changed && rec.enabled {
        let cron = validate_cron_expr(&rec.cron_expr).map_err(|e| e.to_string())?;
        let tz = validate_timezone(&rec.timezone).map_err(|e| e.to_string())?;
        validate_min_interval(&cron, tz, DEFAULT_MIN_INTERVAL_SECONDS)
            .map_err(|e| e.to_string())?;
        rec.next_execution_at = next_occurrence(&cron, tz, &Utc::now());
    }

    Ok(cron_changed)
}

/// `PUT /v1/recurring/{id}` -- update a recurring action.
#[utoipa::path(
    put,
    path = "/v1/recurring/{id}",
    tag = "Recurring Actions",
    summary = "Update a recurring action",
    description = "Updates fields of an existing recurring action. Recalculates the next execution time if the cron expression or timezone changes.",
    params(("id" = String, Path, description = "Recurring action ID")),
    request_body(content = UpdateRecurringRequest, description = "Fields to update"),
    responses(
        (status = 200, description = "Updated recurring action", body = RecurringDetailResponse),
        (status = 400, description = "Validation error", body = ErrorResponse),
        (status = 404, description = "Not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    )
)]
pub async fn update_recurring(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    Path(id): Path<String>,
    ScopedJson(req): ScopedJson<UpdateRecurringRequest>,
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

    if !identity.is_authorized(
        &req.tenant,
        &req.namespace,
        &action.action_template.provider,
        &action.action_template.action_type,
    ) {
        return error_response(
            StatusCode::FORBIDDEN,
            &format!(
                "forbidden: no grant covers provider={}, action={}",
                action.action_template.provider, action.action_template.action_type
            ),
        );
    }

    let cron_changed = match apply_recurring_updates(&mut action, req) {
        Ok(changed) => changed,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!(ErrorResponse { error })),
            )
                .into_response();
        }
    };

    action.updated_at = Utc::now();

    if let Err(e) = save_recurring(state_store.as_ref(), &action, enc).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!(ErrorResponse { error: e })),
        )
            .into_response();
    }

    if cron_changed && action.enabled {
        let _ = remove_pending(
            state_store.as_ref(),
            &action.namespace,
            &action.tenant,
            &action.id,
        )
        .await;
        if let Err(e) = index_pending(state_store.as_ref(), &action).await {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!(ErrorResponse { error: e })),
            )
                .into_response();
        }
    }

    if let Some(audit) = &state.audit {
        let record = build_audit_record(&action, "update", &identity.id);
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

/// `DELETE /v1/recurring/{id}` -- delete a recurring action.
#[utoipa::path(
    delete,
    path = "/v1/recurring/{id}",
    tag = "Recurring Actions",
    summary = "Delete a recurring action",
    description = "Removes a recurring action from the state store and timeout index.",
    params(
        ("id" = String, Path, description = "Recurring action ID"),
        RecurringNamespaceParams,
    ),
    responses(
        (status = 204, description = "Recurring action deleted"),
        (status = 404, description = "Not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    )
)]
pub async fn delete_recurring(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    Path(id): Path<String>,
    ScopedQuery(params): ScopedQuery<RecurringNamespaceParams>,
) -> impl IntoResponse {
    if !identity.can_manage_scope(&params.tenant, &params.namespace) {
        return tenant_forbidden(&params.namespace, &params.tenant);
    }
    let gw = state.gateway.as_ref();
    let state_store = gw.state_store();
    let enc = gw.payload_encryptor();

    // Verify the recurring action exists.
    let rec = match load_recurring(
        state_store.as_ref(),
        &params.namespace,
        &params.tenant,
        &id,
        enc,
    )
    .await
    {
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

    // Atomically delete definition, decrement scope counter, and remove pending index.
    match acteon_state::delete_recurring_atomic(
        state_store.as_ref(),
        &params.namespace,
        &params.tenant,
        &id,
    )
    .await
    {
        Ok(true) => {}
        Ok(false) => {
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
                Json(serde_json::json!(ErrorResponse {
                    error: e.to_string(),
                })),
            )
                .into_response();
        }
    }

    // Record audit event.
    if let Some(audit) = &state.audit {
        let record = build_audit_record(&rec, "delete", &identity.id);
        if let Err(e) = audit.record(record).await {
            tracing::warn!(error = %e, "audit recording failed");
        }
    }

    StatusCode::NO_CONTENT.into_response()
}
