use super::push::*;
use super::rpc::*;
use super::*;

struct V1TaskStreamState {
    rx: broadcast::Receiver<StreamEvent>,
    engine: TaskEngine,
    scope: TaskScope,
    task_id: String,
    request_id: Value,
    initial: Option<Value>,
    done: bool,
    close_on_interrupt: bool,
    _guard: ConnectionGuard,
}

pub(super) struct V1TaskStreamSeed {
    pub(super) task_id: String,
    pub(super) initial_task: Value,
    pub(super) request_id: Value,
    pub(super) close_on_interrupt: bool,
}

fn v1_stream_response_event(id: &Value, result: Value) -> Option<Event> {
    serde_json::to_string(&success_response(id.clone(), result))
        .ok()
        .map(|data| Event::default().data(data))
}

pub(super) fn v1_status_update(
    task: &Task,
    state: TaskState,
    timestamp: DateTime<Utc>,
) -> Result<Value, A2aError> {
    acteon_gateway::task_engine::project_task_status_push_payload(task, state, timestamp)
        .map_err(|_| A2aError::internal("internal error"))
}

pub(crate) fn project_v1_status_update(
    task: &Task,
    state: TaskState,
    timestamp: DateTime<Utc>,
) -> Option<Value> {
    v1_status_update(task, state, timestamp).ok()
}

pub(super) fn v1_artifact_update(
    task: &Task,
    artifact_id: &str,
    last_chunk: bool,
) -> Option<Value> {
    acteon_gateway::task_engine::project_task_artifact_push_payload(task, artifact_id, last_chunk)
        .ok()
}

pub(crate) fn project_v1_artifact_update(
    task: &Task,
    artifact_id: &str,
    last_chunk: bool,
) -> Option<Value> {
    v1_artifact_update(task, artifact_id, last_chunk)
}

pub(super) fn make_v1_task_stream(
    rx: broadcast::Receiver<StreamEvent>,
    engine: TaskEngine,
    scope: TaskScope,
    seed: V1TaskStreamSeed,
    guard: ConnectionGuard,
) -> impl Stream<Item = Result<Event, Infallible>> {
    let mut initial = serde_json::Map::new();
    initial.insert("task".into(), seed.initial_task);
    let state = V1TaskStreamState {
        rx,
        engine,
        scope,
        task_id: seed.task_id,
        request_id: seed.request_id,
        initial: Some(Value::Object(initial)),
        done: false,
        close_on_interrupt: seed.close_on_interrupt,
        _guard: guard,
    };

    futures::stream::unfold(state, |mut state| async move {
        if state.done {
            return None;
        }
        if let Some(initial) = state.initial.take() {
            let event = v1_stream_response_event(&state.request_id, initial)?;
            return Some((Ok(event), state));
        }

        loop {
            let event = match state.rx.recv().await {
                Ok(event) => event,
                Err(broadcast::error::RecvError::Closed) => return None,
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    let task = state
                        .engine
                        .get_task(&state.scope, &state.task_id)
                        .await
                        .ok()
                        .flatten()?;
                    state.done = task.status.state.is_terminal()
                        || (state.close_on_interrupt && task.status.state.is_interrupt());
                    let result = serde_json::json!({"task": project_v1_task(&task).ok()?});
                    let frame = v1_stream_response_event(&state.request_id, result)?;
                    return Some((Ok(frame), state));
                }
            };
            if event.namespace != state.scope.namespace
                || event.tenant != state.scope.tenant
                || event.action_type.as_deref() != Some("a2a.task")
                || event.action_id.as_deref() != Some(state.task_id.as_str())
            {
                continue;
            }

            let task = state
                .engine
                .get_task(&state.scope, &state.task_id)
                .await
                .ok()
                .flatten()?;
            let (result, closes_stream) = match &event.event_type {
                StreamEventType::TaskTransitioned { to, .. } => (
                    v1_status_update(&task, *to, event.timestamp).ok(),
                    to.is_terminal() || (state.close_on_interrupt && to.is_interrupt()),
                ),
                StreamEventType::TaskArtifactUpdated {
                    artifact_id,
                    last_chunk,
                    ..
                } => (v1_artifact_update(&task, artifact_id, *last_chunk), false),
                // StreamResponse task lifecycles permit Task first, followed
                // by status/artifact updates. In particular, a Message is a
                // standalone response that closes the stream, so history
                // notifications remain in the durable Task snapshot.
                _ => (None, false),
            };
            let Some(result) = result else {
                continue;
            };
            state.done = closes_stream;
            let frame = v1_stream_response_event(&state.request_id, result)?;
            return Some((Ok(frame), state));
        }
    })
}

fn v1_stream_rpc_error(id: Value, error: &A2aError) -> Response {
    (
        StatusCode::OK,
        version_header(),
        Json(error_response(id, error)),
    )
        .into_response()
}

#[allow(clippy::too_many_lines)]
pub(super) async fn handle_v1_streaming_rpc(
    state: &AppState,
    engine: &TaskEngine,
    scope: &TaskScope,
    parsed: &Value,
    actor: &str,
) -> Response {
    let Some(object) = parsed.as_object() else {
        return v1_stream_rpc_error(
            Value::Null,
            &A2aError::new(INVALID_REQUEST, "streaming requests must be JSON objects"),
        );
    };
    let request_id = object.get("id").cloned().unwrap_or(Value::Null);
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") || !object.contains_key("id") {
        return v1_stream_rpc_error(
            request_id,
            &A2aError::new(
                INVALID_REQUEST,
                "streaming requests require jsonrpc \"2.0\" and an id",
            ),
        );
    }
    let method = object
        .get("method")
        .and_then(Value::as_str)
        .expect("streaming dispatcher is entered only for a string method");
    let params = object.get("params").cloned().unwrap_or(Value::Null);
    if let Err(error) = validate_v1_params_tenant(&params, scope) {
        return v1_stream_rpc_error(request_id, &error);
    }
    if let Err(error) = ensure_v1_streaming_supported(state, scope).await {
        return v1_stream_rpc_error(request_id, &error);
    }

    let Some(registry) = state.connection_registry.as_ref() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            version_header(),
            Json(ErrorResponse {
                error: "SSE streaming is not enabled".into(),
            }),
        )
            .into_response();
    };
    let bucket = format!("{}:{}", scope.namespace, scope.tenant);
    let Some(guard) = registry.try_acquire(&bucket).await else {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            version_header(),
            Json(ErrorResponse {
                error: "too many concurrent SSE connections for this tenant".into(),
            }),
        )
            .into_response();
    };

    // Register before the send/fetch operation. A transition racing with the
    // initial snapshot remains buffered in this receiver and cannot be lost.
    let gateway = state.gateway.as_ref();
    let rx = gateway.stream_tx().subscribe();

    let (task, close_on_interrupt) = match method {
        "SendStreamingMessage" => {
            if let Err(error) = v1_return_immediately(&params) {
                return v1_stream_rpc_error(request_id, &error);
            }
            match method_send_v1_immediate(Some(state), engine, scope, params, actor).await {
                Ok(task) => (task, true),
                Err(error) => return v1_stream_rpc_error(request_id, &error),
            }
        }
        "SubscribeToTask" => {
            let parsed = match serde_json::from_value::<V1SubscribeParams>(params) {
                Ok(parsed) => parsed,
                Err(error) => {
                    return v1_stream_rpc_error(
                        request_id,
                        &A2aError::invalid_params(format!("invalid params: {error}")),
                    );
                }
            };
            if let Err(error) = validate_v1_tenant(parsed.tenant.as_deref(), scope) {
                return v1_stream_rpc_error(request_id, &error);
            }
            match engine.get_task(scope, &parsed.id).await {
                Ok(Some(task)) if task.status.state.is_terminal() => {
                    return v1_stream_rpc_error(
                        request_id,
                        &A2aError::new(
                            UNSUPPORTED_OPERATION,
                            "a terminal task cannot be subscribed to",
                        ),
                    );
                }
                Ok(Some(task)) => (task, false),
                Ok(None) => {
                    return v1_stream_rpc_error(request_id, &A2aError::task_not_found(&parsed.id));
                }
                Err(error) => return v1_stream_rpc_error(request_id, &error.into()),
            }
        }
        _ => unreachable!("non-streaming method entered streaming dispatcher"),
    };

    let initial_task = match project_v1_task(&task) {
        Ok(task) => task,
        Err(error) => return v1_stream_rpc_error(request_id, &error),
    };
    let event_stream = make_v1_task_stream(
        rx,
        engine.clone(),
        scope.clone(),
        V1TaskStreamSeed {
            task_id: task.id,
            initial_task,
            request_id,
            close_on_interrupt,
        },
        guard,
    );
    (
        version_header(),
        Sse::new(event_stream).keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(15))
                .text("ping"),
        ),
    )
        .into_response()
}
