use super::push::*;
use super::stream::*;
use super::*;

// A2A method parameters
// ---------------------------------------------------------------------

/// `message/send` params — A2A `MessageSendParams`. Only `message` is
/// consumed in this phase; `configuration` / `metadata` are accepted
/// (and ignored) so spec-compliant clients are not rejected.
#[derive(Debug, Deserialize)]
pub struct MessageSendParams {
    pub(super) message: TaskMessage,
}

/// `tasks/get` params — A2A `TaskQueryParams`.
#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub(super) struct TaskQueryParams {
    pub(super) id: String,
    /// Trim the returned `history` to its most recent N messages.
    #[serde(default)]
    pub(super) history_length: Option<usize>,
}

/// `tasks/cancel` params — A2A `TaskIdParams`.
#[derive(Debug, Deserialize)]
pub(super) struct TaskIdParams {
    pub(super) id: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct V1SubscribeParams {
    #[serde(default)]
    pub(super) tenant: Option<String>,
    pub(super) id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ListTasksParams {
    #[serde(default)]
    pub(super) tenant: Option<String>,
    #[serde(default)]
    context_id: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    page_size: Option<usize>,
    #[serde(default)]
    page_token: Option<String>,
    #[serde(default)]
    pub(super) history_length: Option<usize>,
    #[serde(default)]
    status_timestamp_after: Option<DateTime<Utc>>,
    #[serde(default)]
    include_artifacts: bool,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct ListTasksCursor {
    last_id: String,
    last_updated_at: DateTime<Utc>,
    context_id: Option<String>,
    status: Option<String>,
    pub(super) history_length: Option<usize>,
    status_timestamp_after: Option<DateTime<Utc>>,
    include_artifacts: bool,
}

fn parse_v1_task_state(value: &str) -> Result<Option<TaskState>, A2aError> {
    match value {
        "TASK_STATE_UNSPECIFIED" => Ok(None),
        "TASK_STATE_SUBMITTED" => Ok(Some(TaskState::Submitted)),
        "TASK_STATE_WORKING" => Ok(Some(TaskState::Working)),
        "TASK_STATE_COMPLETED" => Ok(Some(TaskState::Completed)),
        "TASK_STATE_FAILED" => Ok(Some(TaskState::Failed)),
        "TASK_STATE_CANCELED" => Ok(Some(TaskState::Canceled)),
        "TASK_STATE_INPUT_REQUIRED" => Ok(Some(TaskState::InputRequired)),
        "TASK_STATE_AUTH_REQUIRED" => Ok(Some(TaskState::AuthRequired)),
        "TASK_STATE_REJECTED" => Ok(Some(TaskState::Rejected)),
        _ => Err(A2aError::invalid_params(format!(
            "unsupported TaskState '{value}'"
        ))),
    }
}

fn decode_list_tasks_cursor(value: &str) -> Result<ListTasksCursor, A2aError> {
    let bytes = URL_SAFE_NO_PAD
        .decode(value)
        .map_err(|_| A2aError::invalid_params("invalid pageToken"))?;
    serde_json::from_slice(&bytes).map_err(|_| A2aError::invalid_params("invalid pageToken"))
}

fn encode_list_tasks_cursor(cursor: &ListTasksCursor) -> Result<String, A2aError> {
    serde_json::to_vec(cursor)
        .map(|bytes| URL_SAFE_NO_PAD.encode(bytes))
        .map_err(|_| A2aError::internal("internal error"))
}

fn parse_list_tasks_v1_params(
    scope: &TaskScope,
    params: &ListTasksParams,
) -> Result<
    (
        usize,
        Option<acteon_core::TaskState>,
        Option<ListTasksCursor>,
    ),
    A2aError,
> {
    let page_size = params.page_size.unwrap_or(50);
    if !(1..=100).contains(&page_size) {
        return Err(A2aError::invalid_params(
            "pageSize must be between 1 and 100",
        ));
    }
    if params
        .history_length
        .is_some_and(|length| length > i32::MAX as usize)
    {
        return Err(A2aError::invalid_params(
            "historyLength exceeds the A2A int32 range",
        ));
    }
    validate_v1_tenant(params.tenant.as_deref(), scope)?;
    let status = params
        .status
        .as_deref()
        .map(parse_v1_task_state)
        .transpose()?
        .flatten();
    let cursor = params
        .page_token
        .as_deref()
        .map(decode_list_tasks_cursor)
        .transpose()?;
    if let Some(cursor) = &cursor
        && (cursor.context_id != params.context_id
            || cursor.status != params.status
            || cursor.history_length != params.history_length
            || cursor.status_timestamp_after != params.status_timestamp_after
            || cursor.include_artifacts != params.include_artifacts)
    {
        return Err(A2aError::invalid_params(
            "pageToken does not match the current filters",
        ));
    }
    Ok((page_size, status, cursor))
}

pub(super) async fn method_list_tasks_v1(
    engine: &TaskEngine,
    scope: &TaskScope,
    params: ListTasksParams,
) -> Result<Value, A2aError> {
    let (page_size, status, cursor) = parse_list_tasks_v1_params(scope, &params)?;

    let mut tasks = engine.list_tasks(scope).await?;
    tasks.retain(|task| {
        params
            .context_id
            .as_ref()
            .is_none_or(|context| task.context_id.as_ref() == Some(context))
            && status.is_none_or(|expected| task.status.state == expected)
            && params
                .status_timestamp_after
                .is_none_or(|after| task.status.timestamp >= after)
    });
    tasks.sort_by(|left, right| {
        right
            .updated_at
            .cmp(&left.updated_at)
            .then_with(|| left.id.cmp(&right.id))
    });
    let total_size = tasks.len();
    if let Some(cursor) = &cursor {
        tasks.retain(|task| {
            task.updated_at < cursor.last_updated_at
                || (task.updated_at == cursor.last_updated_at && task.id > cursor.last_id)
        });
    }
    let has_more = tasks.len() > page_size;
    tasks.truncate(page_size);
    if let Some(history_length) = params.history_length {
        for task in &mut tasks {
            if task.history.len() > history_length {
                task.history = task.history.split_off(task.history.len() - history_length);
            }
        }
    }
    if !params.include_artifacts {
        for task in &mut tasks {
            task.artifacts.clear();
        }
    }
    let projected = tasks
        .iter()
        .map(project_v1_task)
        .collect::<Result<Vec<_>, _>>()?;
    let next_page_token = if has_more {
        let last_id = tasks
            .last()
            .expect("a page with more results contains at least one task")
            .id
            .clone();
        let last_updated_at = tasks
            .last()
            .expect("a page with more results contains at least one task")
            .updated_at;
        encode_list_tasks_cursor(&ListTasksCursor {
            last_id,
            last_updated_at,
            context_id: params.context_id,
            status: params.status,
            history_length: params.history_length,
            status_timestamp_after: params.status_timestamp_after,
            include_artifacts: params.include_artifacts,
        })?
    } else {
        String::new()
    };
    Ok(serde_json::json!({
        "tasks": projected,
        "nextPageToken": next_page_token,
        "pageSize": page_size,
        "totalSize": total_size,
    }))
}

// ---------------------------------------------------------------------
// Method implementations — transport-agnostic
// ---------------------------------------------------------------------

/// Build a Task Engine for one request from the gateway's state store,
/// attaching the gateway's compliance-decorated audit store so A2A
/// task transitions land on the same hash chain as action records.
pub(super) fn task_engine(state: &AppState) -> TaskEngine {
    let gw = state.gateway.as_ref();
    let mut engine = TaskEngine::new(gw.state_store().clone())
        .with_clock(gw.clock())
        .with_legacy_task_access();
    if let Some(audit) = gw.audit_store() {
        engine = engine.with_audit(audit);
    }
    // Wire the gateway's SSE broadcast so Task transitions land on the
    // same channel as the rest of the gateway's stream events; an A2A
    // subscriber can then filter for `action_type = "a2a.task"`.
    engine = engine.with_stream_tx(gw.stream_tx().clone());
    engine
}

/// `message/send` — send a message to an agent.
///
/// A message carrying a `taskId` continues that task (the message is
/// appended to its history); a message without one mints a fresh
/// `Submitted` task. Either way the result is the resulting [`Task`].
#[cfg(test)]
pub(super) async fn method_message_send(
    engine: &TaskEngine,
    scope: &TaskScope,
    params: MessageSendParams,
) -> Result<Task, A2aError> {
    method_message_send_as(engine, scope, params, "a2a").await
}

pub(super) async fn method_message_send_as(
    engine: &TaskEngine,
    scope: &TaskScope,
    params: MessageSendParams,
    actor: &str,
) -> Result<Task, A2aError> {
    method_message_send_as_with_push(engine, scope, params, actor, None).await
}

pub(super) async fn method_message_send_as_with_push(
    engine: &TaskEngine,
    scope: &TaskScope,
    params: MessageSendParams,
    actor: &str,
    inline_push: Option<super::a2a_push::SetPushConfigInput>,
) -> Result<Task, A2aError> {
    let mut message = params.message;
    if message.parts.is_empty() {
        return Err(A2aError::invalid_params("message.parts must not be empty"));
    }
    if let Some(task_id) = message.task_id.clone() {
        let task = engine
            .get_task(scope, &task_id)
            .await?
            .ok_or_else(|| A2aError::task_not_found(&task_id))?;
        if message.context_id.is_none() {
            // A2A permits a continuation to carry only taskId. The server
            // infers the task's context; an explicitly supplied context must
            // still match exactly.
            message.context_id.clone_from(&task.context_id);
        } else if message.context_id != task.context_id {
            return Err(A2aError::invalid_params(
                "message.contextId must exactly match the existing task",
            ));
        }
        let inline_push = inline_push.map(|input| {
            materialize_inline_push_config(scope, &task_id, input, engine.clock().now())
        });
        match task.status.state {
            TaskState::InputRequired => {
                let challenge_id = message
                    .metadata
                    .get(acteon_core::TASK_CHALLENGE_ID_METADATA_KEY)
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .ok_or_else(|| {
                        A2aError::invalid_params(
                            "an InputRequired response must include metadata.acteon.challengeId",
                        )
                    })?;
                if task.pending_approval_id.as_deref() != Some(challenge_id.as_str()) {
                    return Err(A2aError::invalid_params(
                        "metadata.acteon.challengeId is not the task's active challenge",
                    ));
                }
                if let Some(config) = inline_push {
                    engine.upsert_push_config(scope, &task_id, config).await?;
                }
                Ok(engine
                    .resolve_input(scope, &task_id, &challenge_id, message, actor)
                    .await?
                    .0)
            }
            TaskState::AuthRequired => Err(A2aError::invalid_params(
                "AuthRequired must be fulfilled through a trusted authorization flow; an A2A message cannot grant authority",
            )),
            state if state.is_terminal() => Err(A2aError::invalid_params(format!(
                "task '{task_id}' is terminal ({}) and cannot accept messages",
                state.as_str()
            ))),
            _ => {
                if let Some(config) = inline_push {
                    engine.upsert_push_config(scope, &task_id, config).await?;
                }
                Ok(engine.append_history(scope, &task_id, message).await?)
            }
        }
    } else {
        // Mint a new task with this message as its first history entry.
        let task_id = uuid::Uuid::now_v7().to_string();
        let now = engine.clock().now();
        let mut task = Task::new_at(&task_id, &scope.namespace, &scope.tenant, now);
        task.context_id.clone_from(&message.context_id);
        // Bind the message to the task it now belongs to.
        message.task_id = Some(task_id.clone());
        task.append_history_at(message, now)
            .map_err(|e| A2aError::invalid_params(e.to_string()))?;
        let configs = inline_push
            .map(|input| materialize_inline_push_config(scope, &task_id, input, now))
            .into_iter()
            .collect();
        Ok(engine.create_task_with_push_configs(task, configs).await?)
    }
}

pub(super) fn materialize_inline_push_config(
    scope: &TaskScope,
    task_id: &str,
    input: super::a2a_push::SetPushConfigInput,
    now: DateTime<Utc>,
) -> acteon_core::TaskPushNotificationConfig {
    acteon_core::TaskPushNotificationConfig {
        id: input.id.unwrap_or_else(|| uuid::Uuid::now_v7().to_string()),
        task_id: task_id.into(),
        namespace: scope.namespace.clone(),
        tenant: scope.tenant.clone(),
        url: input.url,
        token: input.token,
        token_ref: input.token_ref,
        authentication: input.authentication,
        created_at: now,
        updated_at: now,
    }
}

pub(super) fn v1_return_immediately(params: &Value) -> Result<bool, A2aError> {
    let Some(configuration) = params.get("configuration") else {
        return Ok(false);
    };
    if configuration.is_null() {
        return Ok(false);
    }
    let Some(configuration) = configuration.as_object() else {
        return Err(A2aError::invalid_params("configuration must be an object"));
    };
    match configuration.get("returnImmediately") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(A2aError::invalid_params(
            "configuration.returnImmediately must be a boolean",
        )),
    }
}

/// Maximum number of requests allowed in a single JSON-RPC 2.0 batch payload.
const MAX_JSONRPC_BATCH: usize = 100;

/// Maximum time `SendMessage` (`returnImmediately = false`) waits for a task
/// to reach a terminal or interrupt state before returning its current snapshot.
const V1_SEND_WAIT_TIMEOUT: Duration = Duration::from_secs(60);

pub(super) async fn await_v1_send_completion(
    engine: &TaskEngine,
    scope: &TaskScope,
    initial: Task,
) -> Result<Task, A2aError> {
    if initial.status.state.is_terminal() || initial.status.state.is_interrupt() {
        return Ok(initial);
    }
    let deadline = tokio::time::Instant::now() + V1_SEND_WAIT_TIMEOUT;
    let mut latest = initial;
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Ok(latest);
        }
        tokio::time::sleep(Duration::from_millis(100).min(deadline - now)).await;
        let task = engine
            .get_task(scope, &latest.id)
            .await?
            .ok_or_else(|| A2aError::task_not_found(&latest.id))?;
        if task.status.state.is_terminal() || task.status.state.is_interrupt() {
            return Ok(task);
        }
        latest = task;
    }
}

/// `tasks/get` — fetch a task by id, optionally trimming its history.
pub(super) async fn method_tasks_get(
    engine: &TaskEngine,
    scope: &TaskScope,
    params: TaskQueryParams,
) -> Result<Task, A2aError> {
    let mut task = engine
        .get_task(scope, &params.id)
        .await?
        .ok_or_else(|| A2aError::task_not_found(&params.id))?;
    if let Some(limit) = params.history_length
        && task.history.len() > limit
    {
        let drop = task.history.len() - limit;
        task.history.drain(0..drop);
    }
    Ok(task)
}

/// `tasks/cancel` — cancel a task. A task already in a terminal state
/// yields [`TASK_NOT_CANCELABLE`].
///
/// If the task is bridge-backed (`Task.chain_id` set) **and** an
/// [`AppState`] is provided, the cancel propagates to the linked
/// Acteon Chain via `Gateway::cancel_chain`; the chain-side bridge
/// hook then projects `Cancelled` back onto the task and we re-fetch
/// the result. With no `AppState` (e.g. unit tests) cancel goes
/// engine-only.
pub(super) async fn method_tasks_cancel(
    state: Option<&AppState>,
    engine: &TaskEngine,
    scope: &TaskScope,
    params: TaskIdParams,
) -> Result<Task, A2aError> {
    let task = engine
        .get_task(scope, &params.id)
        .await?
        .ok_or_else(|| A2aError::task_not_found(&params.id))?;
    if task.status.state.is_terminal() {
        return Err(A2aError::task_not_cancelable(&params.id));
    }
    if let (Some(chain_id), Some(app)) = (task.chain_id.clone(), state) {
        let gw = app.gateway.as_ref();
        if let Err(e) = gw
            .cancel_chain(
                &scope.namespace,
                &scope.tenant,
                &chain_id,
                Some("a2a tasks/cancel".into()),
                None,
            )
            .await
        {
            tracing::error!(
                chain_id = %chain_id,
                error = %e,
                "a2a tasks/cancel: chain cancel failed",
            );
            return Err(A2aError::internal("internal error"));
        }

        // The chain IS canceled. The bridge hook attempted to project
        // Cancelled onto the task, but it is best-effort and may have
        // failed (CAS contention etc.). Ensure idempotently: try the
        // transition; if it is already `Canceled` (hook fired) the
        // engine surfaces `Validation(IllegalTransition)`, which we
        // treat as success and re-fetch the canonical row to return.
        return match engine
            .transition_task(scope, &params.id, TaskState::Canceled, None)
            .await
        {
            Ok(t) => Ok(t),
            Err(TaskEngineError::Validation(_)) => engine
                .get_task(scope, &params.id)
                .await?
                .ok_or_else(|| A2aError::task_not_found(&params.id)),
            Err(e) => Err(e.into()),
        };
    }
    Ok(engine
        .transition_task(scope, &params.id, TaskState::Canceled, None)
        .await?)
}

/// `agent/getAuthenticatedExtendedCard` — JSON-RPC counterpart to the
/// public well-known card.
///
/// Loads every `AgentCard` published under the caller's namespace and
/// tenant via the shared discovery helper, returning a single tenant
/// card (verbatim if exactly one is registered, aggregated if several).
/// The method is available only when that resolved card declares the
/// `extended_agent_card` capability.
///
/// The endpoint requires the standard A2A `Dispatch` permission grant
/// (enforced at the JSON-RPC entrypoint), so an unauthenticated caller
/// never reaches this method.
///
/// Returns the canonical A2A unsupported/not-configured errors when the
/// capability or card is absent. `InternalError` is reserved for a state-store
/// read failure.
pub(super) async fn method_agent_get_authenticated_extended_card(
    state: &AppState,
    scope: &TaskScope,
) -> Result<AgentCard, A2aError> {
    use super::a2a_discovery::resolve_tenant_card;
    match resolve_tenant_card(state, &scope.namespace, &scope.tenant).await {
        Ok(Some(card)) if card.capabilities.extended_agent_card => Ok(card),
        Ok(Some(_)) => Err(A2aError::new(
            UNSUPPORTED_OPERATION,
            "the agent does not support an extended card",
        )),
        Ok(None) => Err(A2aError::new(
            EXTENDED_AGENT_CARD_NOT_CONFIGURED,
            "an extended agent card is not configured",
        )),
        Err(_) => Err(A2aError::internal("internal error")),
    }
}

// ---------------------------------------------------------------------
// Push-notification config methods (Phase 4.1)
// ---------------------------------------------------------------------

pub(super) fn normalize_v1_send_params(mut params: Value) -> Value {
    if let Some(role) = params
        .get_mut("message")
        .and_then(Value::as_object_mut)
        .and_then(|message| message.get_mut("role"))
        && let Some(name) = role.as_str()
        && let Some(name) = name.strip_prefix("ROLE_")
    {
        *role = Value::String(name.to_ascii_lowercase());
    }
    params
}

/// A single JSON-RPC error response (HTTP 200, `id` null) — used for
/// failures detected before any request object is dispatched: version
/// mismatch, an unparseable body, an empty batch.
pub(super) fn rpc_single_error(err: &A2aError) -> Response {
    (
        StatusCode::OK,
        version_header(),
        Json(error_response(Value::Null, err)),
    )
        .into_response()
}

/// The outcome of a JSON-RPC payload: a single response, a batch of
/// responses, or nothing at all (the payload was a notification, or a
/// batch of only notifications — the spec says answer with no body).
#[derive(Debug)]
pub(super) enum RpcReply {
    Single(JsonRpcResponse),
    Batch(Vec<JsonRpcResponse>),
    Empty,
}

pub(super) fn is_v1_method(method: &str) -> bool {
    matches!(
        method,
        "SendMessage"
            | "GetTask"
            | "ListTasks"
            | "CancelTask"
            | "GetExtendedAgentCard"
            | "SendStreamingMessage"
            | "SubscribeToTask"
            | "CreateTaskPushNotificationConfig"
            | "GetTaskPushNotificationConfig"
            | "ListTaskPushNotificationConfigs"
            | "DeleteTaskPushNotificationConfig"
    )
}

pub(super) async fn method_send_v1(
    state: Option<&AppState>,
    engine: &TaskEngine,
    scope: &TaskScope,
    params: Value,
    actor: &str,
) -> Result<Value, A2aError> {
    let return_immediately = v1_return_immediately(&params)?;
    let mut task = method_send_v1_immediate(state, engine, scope, params, actor).await?;
    if !return_immediately {
        task = await_v1_send_completion(engine, scope, task).await?;
    }
    Ok(serde_json::json!({"task": project_v1_task(&task)?}))
}

/// Accept a v1 message and return its durable Task immediately. Streaming
/// calls use this path because completion is represented by later SSE frames;
/// the finite `SendMessage` adapter may still wait according to its request
/// configuration after this common acceptance step.
pub(super) async fn method_send_v1_immediate(
    state: Option<&AppState>,
    engine: &TaskEngine,
    scope: &TaskScope,
    params: Value,
    actor: &str,
) -> Result<Task, A2aError> {
    validate_v1_params_tenant(&params, scope)?;
    let inline_push = v1_inline_push_input(&params, scope)?;
    if let Some(inline_push) = &inline_push {
        ensure_v1_push_supported(require_state(state)?, scope).await?;
        validate_inline_push_before_task(scope, inline_push)?;
    }
    let parsed = serde_json::from_value::<MessageSendParams>(normalize_v1_send_params(params))
        .map_err(|e| A2aError::invalid_params(format!("invalid params: {e}")))?;
    let task = method_message_send_as_with_push(engine, scope, parsed, actor, inline_push).await?;
    Ok(task)
}

pub(super) async fn dispatch_v1_method(
    state: Option<&AppState>,
    engine: &TaskEngine,
    scope: &TaskScope,
    method: &str,
    params: Value,
    actor: &str,
) -> Result<Value, A2aError> {
    validate_v1_params_tenant(&params, scope)?;
    match method {
        "SendMessage" => method_send_v1(state, engine, scope, params, actor).await,
        "GetTask" => {
            let parsed = serde_json::from_value::<TaskQueryParams>(params)
                .map_err(|e| A2aError::invalid_params(format!("invalid params: {e}")))?;
            project_v1_task(&method_tasks_get(engine, scope, parsed).await?)
        }
        "ListTasks" => {
            let parsed = serde_json::from_value::<ListTasksParams>(params)
                .map_err(|e| A2aError::invalid_params(format!("invalid params: {e}")))?;
            method_list_tasks_v1(engine, scope, parsed).await
        }
        "CancelTask" => {
            let parsed = serde_json::from_value::<TaskIdParams>(params)
                .map_err(|e| A2aError::invalid_params(format!("invalid params: {e}")))?;
            project_v1_task(&method_tasks_cancel(state, engine, scope, parsed).await?)
        }
        "GetExtendedAgentCard" => {
            let card =
                method_agent_get_authenticated_extended_card(require_state(state)?, scope).await?;
            Ok(super::a2a_discovery::project_v1_card(&card))
        }
        "SendStreamingMessage" | "SubscribeToTask" => Err(A2aError::new(
            UNSUPPORTED_OPERATION,
            "streaming is not supported by this A2A interface",
        )),
        "CreateTaskPushNotificationConfig" => {
            let parsed = serde_json::from_value::<V1PushConfigInput>(params)
                .map_err(|e| A2aError::invalid_params(format!("invalid params: {e}")))?;
            method_push_config_create_v1(require_state(state)?, scope, parsed).await
        }
        "GetTaskPushNotificationConfig" | "DeleteTaskPushNotificationConfig" => {
            let parsed = serde_json::from_value::<V1PushConfigIdParams>(params)
                .map_err(|e| A2aError::invalid_params(format!("invalid params: {e}")))?;
            if method == "GetTaskPushNotificationConfig" {
                method_push_config_get_v1(require_state(state)?, scope, parsed).await
            } else {
                method_push_config_delete_v1(require_state(state)?, scope, parsed).await
            }
        }
        "ListTaskPushNotificationConfigs" => {
            let parsed = serde_json::from_value::<V1PushConfigListParams>(params)
                .map_err(|e| A2aError::invalid_params(format!("invalid params: {e}")))?;
            method_push_config_list_v1(require_state(state)?, scope, parsed).await
        }
        _ => unreachable!("dispatch_v1_method called with a legacy method"),
    }
}

/// Route an A2A method to its implementation. `state` is the
/// production hook for `tasks/cancel`'s chain-cancel propagation and
/// for the discovery-store reads behind `agent/getAuthenticatedExtendedCard`;
/// tests pass `None` for engine-only behavior.
///
/// Returns the method's result already serialized to a JSON `Value` so
/// the dispatcher can carry differently-typed results (`Task`,
/// `AgentCard`) through one signature.
pub(super) async fn dispatch_method(
    state: Option<&AppState>,
    engine: &TaskEngine,
    scope: &TaskScope,
    method: &str,
    params: Value,
    actor: &str,
) -> Result<Value, A2aError> {
    validate_v1_params_tenant(&params, scope)?;
    if is_v1_method(method) {
        return dispatch_v1_method(state, engine, scope, method, params, actor).await;
    }
    match method {
        "message/send" => {
            let p = serde_json::from_value::<MessageSendParams>(params)
                .map_err(|e| A2aError::invalid_params(format!("invalid params: {e}")))?;
            to_value(&method_message_send_as(engine, scope, p, actor).await?)
        }
        "tasks/get" => {
            let p = serde_json::from_value::<TaskQueryParams>(params)
                .map_err(|e| A2aError::invalid_params(format!("invalid params: {e}")))?;
            to_value(&method_tasks_get(engine, scope, p).await?)
        }
        "tasks/cancel" => {
            let p = serde_json::from_value::<TaskIdParams>(params)
                .map_err(|e| A2aError::invalid_params(format!("invalid params: {e}")))?;
            to_value(&method_tasks_cancel(state, engine, scope, p).await?)
        }
        "agent/getAuthenticatedExtendedCard" => {
            // The discovery store hangs off `AppState`; without it the
            // method has no card source. In tests that pass `None` the
            // method is unavailable — an honest error rather than a
            // fabricated empty card.
            let Some(s) = state else {
                return Err(A2aError::new(
                    INTERNAL_ERROR,
                    "extended-card discovery is unavailable in this dispatcher",
                ));
            };
            to_value(&method_agent_get_authenticated_extended_card(s, scope).await?)
        }
        "tasks/pushNotificationConfig/set" => {
            // Param validation runs before `require_state` so a
            // malformed body reports INVALID_PARAMS even when the
            // dispatcher is wired without an `AppState` (in tests).
            let p = serde_json::from_value::<PushConfigSetParams>(params)
                .map_err(|e| A2aError::invalid_params(format!("invalid params: {e}")))?;
            let s = require_state(state)?;
            to_value(&method_push_config_set(s, scope, p).await?)
        }
        "tasks/pushNotificationConfig/get" => {
            let p = serde_json::from_value::<PushConfigIdParams>(params)
                .map_err(|e| A2aError::invalid_params(format!("invalid params: {e}")))?;
            let s = require_state(state)?;
            to_value(&method_push_config_get(s, scope, p).await?)
        }
        "tasks/pushNotificationConfig/list" => {
            let p = serde_json::from_value::<PushConfigListParams>(params)
                .map_err(|e| A2aError::invalid_params(format!("invalid params: {e}")))?;
            let s = require_state(state)?;
            to_value(&method_push_config_list(s, scope, p).await?)
        }
        "tasks/pushNotificationConfig/delete" => {
            let p = serde_json::from_value::<PushConfigIdParams>(params)
                .map_err(|e| A2aError::invalid_params(format!("invalid params: {e}")))?;
            let s = require_state(state)?;
            method_push_config_delete(s, scope, p).await?;
            Ok(Value::Null)
        }
        other => Err(A2aError::new(
            METHOD_NOT_FOUND,
            format!("method '{other}' is not supported"),
        )),
    }
}

/// Methods that touch the state store directly (push-config CRUD,
/// extended card) need the `AppState`. In tests that pass `None` we
/// answer with a honest `InternalError` rather than acting on a
/// fabricated empty store.
pub(super) fn require_state(state: Option<&AppState>) -> Result<&AppState, A2aError> {
    state.ok_or_else(|| {
        A2aError::new(
            INTERNAL_ERROR,
            "this method is unavailable in the dispatcher (no AppState)",
        )
    })
}

/// Serialize a method result for the JSON-RPC envelope. A failure here
/// is a server-internal bug (every method's return type is `Serialize`),
/// so it is mapped to JSON-RPC `-32603 InternalError` with a generic
/// message — never leaking the underlying serde diagnostic.
pub(super) fn to_value<T: Serialize>(value: &T) -> Result<Value, A2aError> {
    serde_json::to_value(value).map_err(|_| A2aError::internal("internal error"))
}

/// Dispatch one JSON-RPC request object.
///
/// Returns `None` when the object is a **notification** — a request
/// with no `id` member: per JSON-RPC 2.0 it is still processed, but
/// the server MUST NOT answer it (even if it is otherwise malformed).
/// Returns `Some(response)` for an id-bearing request.
pub(super) async fn dispatch_rpc_value(
    state: Option<&AppState>,
    engine: &TaskEngine,
    scope: &TaskScope,
    value: &Value,
    actor: &str,
) -> Option<JsonRpcResponse> {
    let Some(obj) = value.as_object() else {
        // Not an object — cannot be a notification (no `id` to be
        // absent *from*), so it is an Invalid Request.
        return Some(error_response(
            Value::Null,
            &A2aError::new(INVALID_REQUEST, "request must be a JSON object"),
        ));
    };
    // Presence of the `id` member — not its value — decides
    // notification vs. request. A present `"id": null` is a request.
    let is_notification = !obj.contains_key("id");
    let id = obj.get("id").cloned().unwrap_or(Value::Null);

    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return (!is_notification).then(|| {
            error_response(
                id.clone(),
                &A2aError::new(INVALID_REQUEST, "the jsonrpc field must be \"2.0\""),
            )
        });
    }
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        return (!is_notification).then(|| {
            error_response(
                id.clone(),
                &A2aError::new(INVALID_REQUEST, "missing or non-string method"),
            )
        });
    };
    let params = obj.get("params").cloned().unwrap_or(Value::Null);
    let outcome = dispatch_method(state, engine, scope, method, params, actor).await;
    if is_notification {
        // Processed; a notification is answered with nothing.
        return None;
    }
    Some(match outcome {
        Ok(value) => success_response(id, value),
        Err(e) => error_response(id, &e),
    })
}

/// Process a parsed JSON-RPC payload — a single request object or a
/// batch array.
#[cfg(test)]
pub(super) async fn handle_rpc_payload(
    state: Option<&AppState>,
    engine: &TaskEngine,
    scope: &TaskScope,
    parsed: Value,
) -> RpcReply {
    handle_rpc_payload_as(state, engine, scope, parsed, "a2a").await
}

pub(super) async fn handle_rpc_payload_as(
    state: Option<&AppState>,
    engine: &TaskEngine,
    scope: &TaskScope,
    parsed: Value,
    actor: &str,
) -> RpcReply {
    match parsed {
        Value::Array(items) => {
            if items.is_empty() {
                return RpcReply::Single(error_response(
                    Value::Null,
                    &A2aError::new(INVALID_REQUEST, "a batch request must not be empty"),
                ));
            }
            if items.len() > MAX_JSONRPC_BATCH {
                return RpcReply::Single(error_response(
                    Value::Null,
                    &A2aError::new(
                        INVALID_REQUEST,
                        format!(
                            "batch size {} exceeds maximum of {MAX_JSONRPC_BATCH}",
                            items.len()
                        ),
                    ),
                ));
            }
            let mut responses = Vec::new();
            for item in &items {
                if let Some(resp) = dispatch_rpc_value(state, engine, scope, item, actor).await {
                    responses.push(resp);
                }
            }
            // A batch of only notifications is answered with no body.
            if responses.is_empty() {
                RpcReply::Empty
            } else {
                RpcReply::Batch(responses)
            }
        }
        obj @ Value::Object(_) => match dispatch_rpc_value(state, engine, scope, &obj, actor).await
        {
            Some(resp) => RpcReply::Single(resp),
            None => RpcReply::Empty,
        },
        _ => RpcReply::Single(error_response(
            Value::Null,
            &A2aError::new(
                INVALID_REQUEST,
                "request must be a JSON object or a batch array",
            ),
        )),
    }
}

/// `POST /a2a` — the A2A JSON-RPC 2.0 endpoint.
///
/// The raw body is parsed here rather than via the `Json` extractor so
/// a malformed body becomes a JSON-RPC parse error (`-32700`) instead
/// of an HTTP 400 the A2A client cannot interpret.
pub async fn a2a_rpc(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    crate::auth::context::ScopedPath((namespace, tenant)): crate::auth::context::ScopedPath<(
        String,
        String,
    )>,
    headers: HeaderMap,
    body: String,
) -> Response {
    if let Err(e) = negotiate_version(&headers) {
        return rpc_single_error(&e);
    }
    if let Err((status, errbody)) = authorize(&identity, &namespace, &tenant) {
        return (status, version_header(), errbody).into_response();
    }
    let parsed: Value = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(e) => {
            return rpc_single_error(&A2aError::new(PARSE_ERROR, format!("parse error: {e}")));
        }
    };
    // The RPC endpoint multiplexes read, execution and administration verbs.
    // Match the REST role ceiling before processing *any* batch member, including
    // notifications, so a mixed batch cannot partially mutate state.
    if !identity.role.has_permission(Permission::OperationsManage)
        && payload_requires_management(&parsed)
    {
        return (
            StatusCode::FORBIDDEN,
            version_header(),
            Json(ErrorResponse {
                error: "A2A method requires OperationsManage permission".into(),
            }),
        )
            .into_response();
    }
    // Operator lifecycle: block a Suspended/Banned caller agent from any
    // request that drives or mutates tasks. Read-only payloads (tasks/get)
    // stay open, so the gate runs only when a write method is present.
    if payload_has_write_method(&parsed)
        && let Err((status, body)) =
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
    if parsed
        .get("method")
        .and_then(Value::as_str)
        .is_some_and(|method| matches!(method, "SendStreamingMessage" | "SubscribeToTask"))
    {
        return handle_v1_streaming_rpc(&state, &engine, &scope, &parsed, actor).await;
    }
    match handle_rpc_payload_as(Some(&state), &engine, &scope, parsed, actor).await {
        RpcReply::Single(resp) => (StatusCode::OK, version_header(), Json(resp)).into_response(),
        RpcReply::Batch(resps) => (StatusCode::OK, version_header(), Json(resps)).into_response(),
        // Notification(s) only — JSON-RPC 2.0 says answer with no body.
        RpcReply::Empty => (StatusCode::NO_CONTENT, version_header()).into_response(),
    }
}

pub(super) fn payload_requires_management(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().any(payload_requires_management),
        // Explicit allowlist: a newly implemented RPC method cannot inherit
        // execution permission just because it shares this HTTP endpoint.
        Value::Object(obj) => {
            let method = obj.get("method").and_then(Value::as_str);
            let inline_push = matches!(method, Some("SendMessage" | "SendStreamingMessage"))
                && obj
                    .get("params")
                    .and_then(|params| params.pointer("/configuration/taskPushNotificationConfig"))
                    .is_some();
            inline_push
                || method.is_some_and(|method| {
                    !matches!(
                        method,
                        "message/send"
                            | "SendMessage"
                            | "SendStreamingMessage"
                            | "tasks/get"
                            | "GetTask"
                            | "ListTasks"
                            | "tasks/cancel"
                            | "CancelTask"
                            | "agent/getAuthenticatedExtendedCard"
                            | "GetExtendedAgentCard"
                            | "SubscribeToTask"
                    )
                })
        }
        _ => false,
    }
}
