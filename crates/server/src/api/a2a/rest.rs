use super::rpc::*;
use super::*;

// ---------------------------------------------------------------------
// REST binding (A2A spec §11)
// ---------------------------------------------------------------------

/// Render a method result for the REST binding: the task as JSON on
/// success, or the mapped HTTP status + error body on failure.
fn rest_result(outcome: Result<Task, A2aError>) -> Response {
    match outcome {
        Ok(task) => (StatusCode::OK, version_header(), Json(task)).into_response(),
        Err(e) => (
            e.http_status(),
            version_header(),
            Json(ErrorResponse { error: e.message }),
        )
            .into_response(),
    }
}

fn versioned_task_response(task: Task, version: u64, history_length: Option<usize>) -> Response {
    let mut response = (StatusCode::OK, version_header(), Json(task)).into_response();
    response.headers_mut().insert(
        header::ETAG,
        HeaderValue::from_str(&task_cursor(version, history_length))
            .expect("fixed task cursor is a valid header"),
    );
    response
}

fn task_not_modified_response(version: u64, history_length: Option<usize>) -> Response {
    let mut response = (StatusCode::NOT_MODIFIED, version_header()).into_response();
    response.headers_mut().insert(
        header::ETAG,
        HeaderValue::from_str(&task_cursor(version, history_length))
            .expect("fixed task cursor is a valid header"),
    );
    response
}

/// `POST /a2a/v1/message:send` — REST binding for
/// `message/send`.
pub async fn a2a_rest_message_send(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    crate::auth::context::ScopedPath((namespace, tenant)): crate::auth::context::ScopedPath<(
        String,
        String,
    )>,
    headers: HeaderMap,
    Json(params): Json<MessageSendParams>,
) -> Response {
    if let Err(e) = negotiate_version(&headers) {
        return rest_result(Err(e));
    }
    if let Err((status, body)) = authorize(&identity, &namespace, &tenant) {
        return (status, version_header(), body).into_response();
    }
    if let Err((status, body)) =
        enforce_agent_routable(&state, &identity, &namespace, &tenant).await
    {
        return (status, version_header(), body).into_response();
    }
    let scope = TaskScope::new(&namespace, &tenant);
    let engine = task_engine(&state);
    let actor = if identity.id.is_empty() {
        identity.auth_method.as_str()
    } else {
        identity.id.as_str()
    };
    let task = match method_message_send_as(&engine, &scope, params, actor).await {
        Ok(task) => task,
        Err(error) => return rest_result(Err(error)),
    };
    match engine.get_task_versioned(&scope, &task.id).await {
        Ok(Some((task, version))) => versioned_task_response(task, version, None),
        Ok(None) => rest_result(Err(A2aError::task_not_found(&task.id))),
        Err(error) => rest_result(Err(error.into())),
    }
}

/// Query string for the REST `tasks/get`.
#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TaskGetQuery {
    #[serde(default)]
    history_length: Option<usize>,
}

/// `GET /a2a/v1/tasks/{id}` — REST binding for
/// `tasks/get`. `?historyLength=N` trims the returned history.
pub async fn a2a_rest_task_get(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    crate::auth::context::ScopedPath((namespace, tenant, id)): crate::auth::context::ScopedPath<(
        String,
        String,
        String,
    )>,
    headers: HeaderMap,
    Query(query): Query<TaskGetQuery>,
) -> Response {
    if let Err(e) = negotiate_version(&headers) {
        return rest_result(Err(e));
    }
    if let Err((status, body)) = authorize(&identity, &namespace, &tenant) {
        return (status, version_header(), body).into_response();
    }
    let scope = TaskScope::new(&namespace, &tenant);
    let engine = task_engine(&state);
    let Some((mut task, version)) = (match engine.get_task_versioned(&scope, &id).await {
        Ok(task) => task,
        Err(error) => return rest_result(Err(error.into())),
    }) else {
        return rest_result(Err(A2aError::task_not_found(&id)));
    };
    let history_length = query.history_length;
    let cursor = task_cursor(version, history_length);
    if headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value == cursor)
    {
        return task_not_modified_response(version, history_length);
    }
    if let Some(limit) = history_length
        && task.history.len() > limit
    {
        let drop = task.history.len() - limit;
        task.history.drain(0..drop);
    }
    versioned_task_response(task, version, history_length)
}

/// `POST /a2a/v1/tasks/{id}:cancel` — REST
/// binding for `tasks/cancel`.
///
/// A2A spec §11 spells this `tasks/{id}:cancel`. axum's router matches
/// whole path segments, so the final segment — `{id}:cancel` — is
/// captured intact and the `:cancel` verb suffix is split off here.
/// Task ids are `[A-Za-z0-9._-]` (no `:`), so the split is
/// unambiguous; a final segment that is not `<id>:cancel` is a
/// method-not-found.
pub async fn a2a_rest_task_cancel(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    crate::auth::context::ScopedPath((namespace, tenant, id_and_verb)): crate::auth::context::ScopedPath<(String, String, String)>,
    headers: HeaderMap,
) -> Response {
    if let Err(e) = negotiate_version(&headers) {
        return rest_result(Err(e));
    }
    if let Err((status, body)) = authorize(&identity, &namespace, &tenant) {
        return (status, version_header(), body).into_response();
    }
    if let Err((status, body)) =
        enforce_agent_routable(&state, &identity, &namespace, &tenant).await
    {
        return (status, version_header(), body).into_response();
    }
    let Some(task_id) = id_and_verb.strip_suffix(":cancel") else {
        return rest_result(Err(A2aError::new(
            METHOD_NOT_FOUND,
            format!("unknown task action '{id_and_verb}' — expected '<id>:cancel'"),
        )));
    };
    let scope = TaskScope::new(&namespace, &tenant);
    let engine = task_engine(&state);
    rest_result(
        method_tasks_cancel(
            Some(&state),
            &engine,
            &scope,
            TaskIdParams {
                id: task_id.to_string(),
            },
        )
        .await,
    )
}

/// `GET /a2a/v1/tasks/{id}/events` — SSE stream
/// of task-lifecycle events.
///
/// Emits `TaskTransitioned`, `TaskHistoryAppended`, and
/// `TaskArtifactUpdated` envelopes for a single task, by subscribing to
/// the gateway-wide broadcast and filtering by `action_id == task_id`.
///
/// Per-tenant concurrent-connection caps come from the same
/// `ConnectionRegistry` that backs `/v1/stream`, so a tenant cannot
/// open more SSE connections via A2A than via the existing transport.
/// Task events are not persisted to the audit store, so `Last-Event-ID`
/// catch-up is intentionally not supported on this endpoint.
pub async fn a2a_task_events(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    crate::auth::context::ScopedPath((namespace, tenant, task_id)): crate::auth::context::ScopedPath<(String, String, String)>,
    headers: HeaderMap,
) -> Response {
    if let Err(e) = negotiate_version(&headers) {
        return rest_result(Err(e));
    }
    if let Err((status, body)) = authorize(&identity, &namespace, &tenant) {
        return (status, version_header(), body).into_response();
    }

    // 404 if the task does not exist — same semantics as the REST GET,
    // so a probe-then-subscribe race can't trick the endpoint into
    // returning an empty SSE stream for a non-existent task.
    let scope = TaskScope::new(&namespace, &tenant);
    let engine = task_engine(&state);
    match engine.get_task(&scope, &task_id).await {
        Ok(Some(_)) => {}
        Ok(None) => {
            return rest_result(Err(A2aError::new(
                TASK_NOT_FOUND,
                format!("task '{task_id}' not found"),
            )));
        }
        Err(e) => return rest_result(Err(e.into())),
    }

    // Per-tenant connection cap — reuses the registry that backs the
    // long-standing `/v1/stream` endpoint. The bucket is keyed by
    // namespace+tenant so an A2A streamer counts against the same
    // shared budget as the rest of that tenant's SSE consumers.
    let Some(conn_registry) = state.connection_registry.as_ref() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            version_header(),
            Json(ErrorResponse {
                error: "SSE streaming is not enabled".to_string(),
            }),
        )
            .into_response();
    };
    let bucket = format!("{namespace}:{tenant}");
    let Some(guard) = conn_registry.try_acquire(&bucket).await else {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            version_header(),
            Json(ErrorResponse {
                error: "too many concurrent SSE connections for this tenant".to_string(),
            }),
        )
            .into_response();
    };

    // Subscribe to the gateway broadcast BEFORE returning, so events
    // emitted between the existence check and the subscribe call are
    // not lost. `stream_tx().subscribe()` opens a new receiver per
    // request — bounded by tokio's broadcast channel capacity.
    let gateway = state.gateway.as_ref();
    let rx = gateway.stream_tx().subscribe();

    // Filter is the same one `/v1/stream` understands: namespace +
    // action_type + action_id pins the stream to events from *this*
    // task only. Tenant isolation runs through the `allowed_tenants`
    // arg, which `make_event_stream` enforces against `event.tenant`.
    let allowed_tenants = Some(vec![tenant.clone()]);
    let query = StreamQuery {
        namespace: Some(namespace.clone()),
        action_type: Some("a2a.task".to_string()),
        outcome: None,
        event_type: None,
        chain_id: None,
        group_id: None,
        action_id: Some(task_id.clone()),
    };

    let event_stream = make_event_stream(rx, allowed_tenants, query, guard, None);

    Sse::new(event_stream)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(15))
                .text("ping"),
        )
        .into_response()
}
