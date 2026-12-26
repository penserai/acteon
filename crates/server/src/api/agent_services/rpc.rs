use super::rpc_push::*;
use super::rpc_stream::*;
use super::*;

#[derive(Serialize)]
pub(super) struct AgentJsonRpcResponse {
    jsonrpc: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) error: Option<AgentJsonRpcError>,
    pub(super) id: Value,
}

#[derive(Serialize)]
pub(super) struct AgentJsonRpcError {
    pub(super) code: i64,
    pub(super) message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) data: Option<Value>,
}

#[derive(Debug)]
pub(super) struct AgentRpcFailure {
    pub(super) code: i64,
    pub(super) message: String,
}

impl AgentRpcFailure {
    pub(super) fn invalid(message: impl Into<String>) -> Self {
        Self {
            code: -32602,
            message: message.into(),
        }
    }

    pub(super) fn unsupported(message: impl Into<String>) -> Self {
        Self {
            code: -32004,
            message: message.into(),
        }
    }

    pub(super) fn task_not_found(id: &str) -> Self {
        Self {
            code: -32001,
            message: format!("task '{id}' not found"),
        }
    }

    pub(super) fn task_not_cancelable(id: &str) -> Self {
        Self {
            code: -32002,
            message: format!("task '{id}' is terminal and cannot be canceled"),
        }
    }

    pub(super) fn push_not_supported(message: impl Into<String>) -> Self {
        Self {
            code: -32003,
            message: message.into(),
        }
    }

    pub(super) fn extended_card_not_configured(message: impl Into<String>) -> Self {
        Self {
            code: -32007,
            message: message.into(),
        }
    }

    pub(super) fn internal() -> Self {
        Self {
            code: -32603,
            message: "internal error".into(),
        }
    }
}

impl From<AgentServiceError> for AgentRpcFailure {
    fn from(cause: AgentServiceError) -> Self {
        match cause {
            AgentServiceError::Invalid | AgentServiceError::Conflict => Self::invalid(
                "the governed agent request is invalid or conflicts with durable state",
            ),
            AgentServiceError::NotFound => Self::task_not_found("unavailable"),
            AgentServiceError::Forbidden => Self {
                code: -32010,
                message: "current governed agent-service authority is required".into(),
            },
            AgentServiceError::Limits => Self {
                code: -32011,
                message: "governed agent-service capacity or budget is exhausted".into(),
            },
            AgentServiceError::Unavailable => Self::internal(),
        }
    }
}

pub(super) fn agent_rpc_success(id: Value, result: Value) -> AgentJsonRpcResponse {
    AgentJsonRpcResponse {
        jsonrpc: "2.0",
        result: Some(result),
        error: None,
        id,
    }
}

pub(super) fn agent_rpc_error(id: Value, failure: AgentRpcFailure) -> AgentJsonRpcResponse {
    let reason = match failure.code {
        -32001 => Some("TASK_NOT_FOUND"),
        -32002 => Some("TASK_NOT_CANCELABLE"),
        -32003 => Some("PUSH_NOTIFICATION_NOT_SUPPORTED"),
        -32004 => Some("UNSUPPORTED_OPERATION"),
        -32007 => Some("EXTENDED_AGENT_CARD_NOT_CONFIGURED"),
        -32009 => Some("VERSION_NOT_SUPPORTED"),
        _ => None,
    };
    AgentJsonRpcResponse {
        jsonrpc: "2.0",
        result: None,
        error: Some(AgentJsonRpcError {
            code: failure.code,
            message: failure.message,
            data: reason.map(|reason| {
                serde_json::json!([{
                    "@type": "type.googleapis.com/google.rpc.ErrorInfo",
                    "reason": reason,
                    "domain": "a2a-protocol.org",
                }])
            }),
        }),
        id,
    }
}

pub(super) fn agent_rpc_response(response: AgentJsonRpcResponse, source: Option<&str>) -> Response {
    let mut response = (
        StatusCode::OK,
        [
            ("a2a-version", A2A_PROTOCOL_VERSION),
            ("cache-control", "no-store"),
        ],
        Json(response),
    )
        .into_response();
    if let Some(source) = source
        && let Ok(value) = HeaderValue::from_str(source)
    {
        response.headers_mut().insert(SOURCE_CONTEXT_HEADER, value);
    }
    response
}

pub(super) fn validate_agent_rpc_tenant(
    params: &Value,
    tenant: &str,
) -> Result<(), AgentRpcFailure> {
    if params
        .get("tenant")
        .and_then(Value::as_str)
        .is_some_and(|selected| !selected.is_empty() && selected != tenant)
    {
        return Err(AgentRpcFailure::invalid(
            "tenant does not match the selected agent interface",
        ));
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct GovernedListTasksParams {
    #[serde(default)]
    tenant: Option<String>,
    #[serde(default)]
    pub(super) context_id: Option<String>,
    #[serde(default)]
    pub(super) status: Option<String>,
    #[serde(default)]
    page_size: Option<usize>,
    #[serde(default)]
    page_token: Option<String>,
    #[serde(default)]
    history_length: Option<usize>,
    #[serde(default)]
    pub(super) status_timestamp_after: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default)]
    pub(super) include_artifacts: bool,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct GovernedListTasksCursor {
    pub(super) schema: u32,
    pub(super) updated_at: chrono::DateTime<chrono::Utc>,
    pub(super) task_id: String,
    pub(super) visibility_binding: String,
    pub(super) page_size: usize,
    pub(super) context_id: Option<String>,
    pub(super) status: Option<String>,
    pub(super) history_length: Option<usize>,
    pub(super) status_timestamp_after: Option<chrono::DateTime<chrono::Utc>>,
    pub(super) include_artifacts: bool,
}

pub(super) fn parse_governed_task_state(value: &str) -> Result<Option<TaskState>, AgentRpcFailure> {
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
        _ => Err(AgentRpcFailure::invalid(format!(
            "unsupported TaskState '{value}'"
        ))),
    }
}

pub(super) fn decode_governed_list_cursor(
    value: &str,
) -> Result<GovernedListTasksCursor, AgentRpcFailure> {
    if value.len() > 8192 {
        return Err(AgentRpcFailure::invalid("invalid pageToken"));
    }
    let bytes = URL_SAFE_NO_PAD
        .decode(value)
        .map_err(|_| AgentRpcFailure::invalid("invalid pageToken"))?;
    let cursor: GovernedListTasksCursor = serde_json::from_slice(&bytes)
        .map_err(|_| AgentRpcFailure::invalid("invalid pageToken"))?;
    if cursor.schema != 1 || uuid::Uuid::parse_str(&cursor.task_id).is_err() {
        return Err(AgentRpcFailure::invalid("invalid pageToken"));
    }
    Ok(cursor)
}

pub(super) fn encode_governed_list_cursor(
    cursor: &GovernedListTasksCursor,
) -> Result<String, AgentRpcFailure> {
    serde_json::to_vec(cursor)
        .map(|bytes| URL_SAFE_NO_PAD.encode(bytes))
        .map_err(|_| AgentRpcFailure::internal())
}

pub(super) fn governed_list_visibility_binding(
    context: &AgentRpcContext<'_>,
    source: Option<&ExecutionContextReference>,
) -> Result<String, AgentRpcFailure> {
    let scoped = context
        .proof
        .scope(context.namespace, context.tenant)
        .map_err(|_| AgentRpcFailure::from(AgentServiceError::Forbidden))?;
    let bytes = serde_json::to_vec(&(
        context.namespace,
        context.tenant,
        context.agent,
        scoped.authentication_source().principal(),
        scoped.credential_reference(),
        scoped.authentication_source().auth_method(),
        source,
    ))
    .map_err(|_| AgentRpcFailure::internal())?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

pub(super) fn agent_rpc_return_immediately(params: &Value) -> Result<bool, AgentRpcFailure> {
    let Some(configuration) = params.get("configuration") else {
        return Ok(false);
    };
    if configuration.is_null() {
        return Ok(false);
    }
    let Some(configuration) = configuration.as_object() else {
        return Err(AgentRpcFailure::invalid("configuration must be an object"));
    };
    match configuration.get("returnImmediately") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(AgentRpcFailure::invalid(
            "configuration.returnImmediately must be a boolean",
        )),
    }
}

pub(super) fn governed_rpc_requires_management(method: &str, params: &Value) -> bool {
    matches!(
        method,
        "CreateTaskPushNotificationConfig"
            | "GetTaskPushNotificationConfig"
            | "ListTaskPushNotificationConfigs"
            | "DeleteTaskPushNotificationConfig"
    ) || matches!(method, "SendMessage" | "SendStreamingMessage")
        && params
            .pointer("/configuration/taskPushNotificationConfig")
            .is_some()
}

pub(super) fn decode_agent_rpc_message(params: &Value) -> Result<TaskMessage, AgentRpcFailure> {
    let mut message = params
        .get("message")
        .cloned()
        .ok_or_else(|| AgentRpcFailure::invalid("params.message is required"))?;
    if let Some(role) = message
        .as_object_mut()
        .and_then(|message| message.get_mut("role"))
        && let Some(role) = role.as_str()
        && let Some(role) = role.strip_prefix("ROLE_")
    {
        *message
            .as_object_mut()
            .expect("role was read from an object")
            .get_mut("role")
            .expect("role still exists") = Value::String(role.to_ascii_lowercase());
    }
    serde_json::from_value(message)
        .map_err(|error| AgentRpcFailure::invalid(format!("invalid params.message: {error}")))
}

pub(super) fn project_governed_v1_task(task: &Task) -> Result<Value, AgentRpcFailure> {
    let mut projected =
        super::a2a::project_v1_task(task).map_err(|_| AgentRpcFailure::internal())?;
    if let Some(metadata) = projected.get_mut("metadata").and_then(Value::as_object_mut) {
        metadata.remove(acteon_gateway::agent_runtime::GOVERNED_TASK_METADATA_KEY);
        if metadata.is_empty() {
            projected
                .as_object_mut()
                .expect("a projected task is an object")
                .remove("metadata");
        }
    }
    Ok(projected)
}

pub(super) fn project_governed_v1_task_with_cancellation(
    task: &Task,
    requested: bool,
    confirmed: bool,
    provider_abort: Option<&acteon_executor::governed::abort::ProviderAbortStatus>,
) -> Result<Value, AgentRpcFailure> {
    let mut projected = project_governed_v1_task(task)?;
    if !requested {
        return Ok(projected);
    }
    let object = projected
        .as_object_mut()
        .ok_or_else(AgentRpcFailure::internal)?;
    let metadata = object
        .entry("metadata")
        .or_insert_with(|| Value::Object(serde_json::Map::new()))
        .as_object_mut()
        .ok_or_else(AgentRpcFailure::internal)?;
    let mut cancellation = serde_json::json!({
        "state": if confirmed { "confirmed" } else { "requested" },
        "futureStartsBlocked": true,
    });
    if let Some(status) = provider_abort {
        cancellation
            .as_object_mut()
            .expect("cancellation projection is an object")
            .insert(
                "providerAbort".into(),
                serde_json::to_value(status).map_err(|_| AgentRpcFailure::internal())?,
            );
    }
    metadata.insert("acteonCancellation".into(), cancellation);
    Ok(projected)
}

pub(super) fn encode_source_context(
    source: Option<&ExecutionContextReference>,
) -> Result<Option<String>, AgentRpcFailure> {
    source
        .map(serde_json::to_vec)
        .transpose()
        .map_err(|_| AgentRpcFailure::internal())
        .map(|raw| raw.map(|raw| URL_SAFE_NO_PAD.encode(raw)))
}

/// Maximum time a synchronous governed `SendMessage` waits for completion
/// before returning the latest observed task snapshot.
const GOVERNED_SEND_WAIT_TIMEOUT: Duration = Duration::from_secs(60);

pub(super) async fn await_governed_agent_task(
    runtime: &crate::execution_authority::ExecutionAuthorityRuntime,
    namespace: &str,
    tenant: &str,
    agent: &str,
    task_id: uuid::Uuid,
    proof: &AuthenticatedExecutionConfiguration,
    source: Option<&acteon_core::ExecutionContextReference>,
) -> Result<Task, AgentRpcFailure> {
    let deadline = tokio::time::Instant::now() + GOVERNED_SEND_WAIT_TIMEOUT;
    loop {
        let observed = runtime
            .observe_agent_service(AgentServiceObservation {
                namespace,
                tenant,
                agent_id: agent,
                task_id,
                authentication: proof,
                source_context: source,
            })
            .await?;
        if observed.task.status.state.is_terminal() || observed.task.status.state.is_interrupt() {
            return Ok(observed.task);
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Ok(observed.task);
        }
        tokio::time::sleep(Duration::from_millis(100).min(deadline - now)).await;
    }
}

pub(super) struct AgentRpcContext<'a> {
    pub(super) state: &'a AppState,
    pub(super) proof: &'a AuthenticatedExecutionConfiguration,
    pub(super) namespace: &'a str,
    pub(super) tenant: &'a str,
    pub(super) agent: &'a str,
    pub(super) headers: &'a HeaderMap,
}

impl AgentRpcContext<'_> {
    pub(super) fn runtime(
        &self,
    ) -> Result<&crate::execution_authority::ExecutionAuthorityRuntime, AgentRpcFailure> {
        self.state
            .execution_authority
            .as_deref()
            .ok_or_else(AgentRpcFailure::internal)
    }

    pub(super) fn observation<'a>(
        &'a self,
        task_id: uuid::Uuid,
        source: Option<&'a acteon_core::ExecutionContextReference>,
    ) -> AgentServiceObservation<'a> {
        AgentServiceObservation {
            namespace: self.namespace,
            tenant: self.tenant,
            agent_id: self.agent,
            task_id,
            authentication: self.proof,
            source_context: source,
        }
    }
}

pub(super) async fn submit_agent_rpc(
    context: &AgentRpcContext<'_>,
    params: &Value,
) -> Result<(Task, Option<ExecutionContextReference>), AgentRpcFailure> {
    let runtime = context.runtime()?;
    let inline_push = governed_inline_push_input(context, params)?;
    let source = parse_source_context(context.headers).map_err(AgentRpcFailure::invalid)?;
    let mut message = decode_agent_rpc_message(params)?;
    let outcome = if let Some(task_id) = message.task_id.clone() {
        let task_id = uuid::Uuid::parse_str(&task_id)
            .map_err(|_| AgentRpcFailure::invalid("message.taskId is invalid"))?;
        let observed = runtime
            .observe_agent_service(context.observation(task_id, source.as_ref()))
            .await?;
        if message.context_id.is_none() {
            message.context_id.clone_from(&observed.task.context_id);
        } else if message.context_id != observed.task.context_id {
            return Err(AgentRpcFailure::invalid(
                "message.contextId must exactly match the existing task",
            ));
        }
        if observed.task.status.state != TaskState::InputRequired {
            return Err(AgentRpcFailure::invalid(
                "only an InputRequired task accepts an A2A continuation message",
            ));
        }
        let challenge_id = message
            .metadata
            .get(acteon_core::TASK_CHALLENGE_ID_METADATA_KEY)
            .and_then(Value::as_str)
            .ok_or_else(|| {
                AgentRpcFailure::invalid(
                    "an InputRequired response must include metadata.acteon.challengeId",
                )
            })?;
        if let Some(mut input) = inline_push {
            if input.id.is_none() {
                input.id =
                    Some(uuid::Uuid::new_v5(&task_id, b"acteon:a2a:inline-push").to_string());
            }
            let scope = TaskScope::new(context.namespace, context.tenant);
            super::a2a_push::save_authorized_config(
                context.state,
                &scope,
                &task_id.to_string(),
                input,
            )
            .await
            .map_err(governed_push_error)?;
        }
        let observed = runtime
            .continue_agent_service(AgentServiceContinuation {
                observation: context.observation(task_id, source.as_ref()),
                challenge_id,
                response: &message,
            })
            .await?;
        (observed.task, source)
    } else {
        let authentication = context
            .state
            .auth
            .as_ref()
            .ok_or_else(AgentRpcFailure::internal)?;
        let parent_input = parse_parent(context.headers).map_err(AgentRpcFailure::invalid)?;
        let parent = parent_input
            .as_ref()
            .map(|(context, permits)| AgentServiceParent { context, permits });
        let initial_push_configs: Vec<_> = inline_push
            .into_iter()
            .map(|input| AgentServiceInitialPushConfig {
                id: input.id,
                url: input.url,
                token: input.token,
                token_ref: input.token_ref,
                authentication: input.authentication,
            })
            .collect();
        let accepted = Box::pin(runtime.accept_agent_service(AgentServiceRequest {
            namespace: context.namespace,
            tenant: context.tenant,
            agent_id: context.agent,
            message: &message,
            authentication: context.proof,
            auth_provider: authentication,
            parent,
            initial_push_configs: &initial_push_configs,
        }))
        .await?;
        (accepted.task, Some(accepted.source_context))
    };
    Ok(outcome)
}

async fn send_agent_rpc(
    context: &AgentRpcContext<'_>,
    params: &Value,
) -> Result<(Value, Option<String>), AgentRpcFailure> {
    let runtime = context.runtime()?;
    let return_immediately = agent_rpc_return_immediately(params)?;
    let (task, source_context) = Box::pin(submit_agent_rpc(context, params)).await?;
    let task_id = uuid::Uuid::parse_str(&task.id).map_err(|_| AgentRpcFailure::internal())?;
    let task = if return_immediately {
        task
    } else {
        await_governed_agent_task(
            runtime,
            context.namespace,
            context.tenant,
            context.agent,
            task_id,
            context.proof,
            source_context.as_ref(),
        )
        .await?
    };
    let encoded_source = encode_source_context(source_context.as_ref())?;
    Ok((
        serde_json::json!({"task": project_governed_v1_task(&task)?}),
        encoded_source,
    ))
}

async fn get_agent_rpc(
    context: &AgentRpcContext<'_>,
    params: &Value,
) -> Result<(Value, Option<String>), AgentRpcFailure> {
    let id = params
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| AgentRpcFailure::invalid("params.id is required"))?;
    let task_id = uuid::Uuid::parse_str(id).map_err(|_| AgentRpcFailure::task_not_found(id))?;
    let source = parse_source_context(context.headers).map_err(AgentRpcFailure::invalid)?;
    let observed = context
        .runtime()?
        .observe_agent_service(context.observation(task_id, source.as_ref()))
        .await?;
    let mut task = observed.task;
    if let Some(history_length) = params.get("historyLength") {
        let history_length = history_length.as_u64().ok_or_else(|| {
            AgentRpcFailure::invalid("params.historyLength must be a non-negative integer")
        })?;
        let history_length = usize::try_from(history_length)
            .map_err(|_| AgentRpcFailure::invalid("params.historyLength is too large"))?;
        if task.history.len() > history_length {
            task.history.drain(0..task.history.len() - history_length);
        }
    }
    Ok((
        project_governed_v1_task_with_cancellation(
            &task,
            observed.future_starts_blocked,
            task.status.state == TaskState::Canceled,
            None,
        )?,
        None,
    ))
}

fn parse_governed_list_params(
    context: &AgentRpcContext<'_>,
    params: &Value,
) -> Result<(GovernedListTasksParams, usize, Option<TaskState>), AgentRpcFailure> {
    let params: GovernedListTasksParams = serde_json::from_value(params.clone())
        .map_err(|error| AgentRpcFailure::invalid(format!("invalid ListTasks params: {error}")))?;
    if params
        .tenant
        .as_deref()
        .is_some_and(|tenant| !tenant.is_empty() && tenant != context.tenant)
    {
        return Err(AgentRpcFailure::invalid(
            "tenant does not match the selected agent interface",
        ));
    }
    let page_size = params.page_size.unwrap_or(50);
    if !(1..=100).contains(&page_size) {
        return Err(AgentRpcFailure::invalid(
            "pageSize must be between 1 and 100",
        ));
    }
    if params
        .history_length
        .is_some_and(|length| length > i32::MAX as usize)
    {
        return Err(AgentRpcFailure::invalid(
            "historyLength exceeds the A2A int32 range",
        ));
    }
    let status = params
        .status
        .as_deref()
        .map(parse_governed_task_state)
        .transpose()?
        .flatten();
    Ok((params, page_size, status))
}

fn validate_governed_list_cursor(
    cursor: &GovernedListTasksCursor,
    visibility_binding: &str,
    page_size: usize,
    params: &GovernedListTasksParams,
) -> Result<(), AgentRpcFailure> {
    if cursor.visibility_binding != visibility_binding
        || cursor.page_size != page_size
        || cursor.context_id != params.context_id
        || cursor.status != params.status
        || cursor.history_length != params.history_length
        || cursor.status_timestamp_after != params.status_timestamp_after
        || cursor.include_artifacts != params.include_artifacts
    {
        return Err(AgentRpcFailure::invalid(
            "pageToken does not match the current caller or filters",
        ));
    }
    Ok(())
}

async fn list_agent_rpc(
    context: &AgentRpcContext<'_>,
    params: &Value,
) -> Result<(Value, Option<String>), AgentRpcFailure> {
    let (params, page_size, status) = parse_governed_list_params(context, params)?;
    let source = parse_source_context(context.headers).map_err(AgentRpcFailure::invalid)?;
    let visibility_binding = governed_list_visibility_binding(context, source.as_ref())?;
    let cursor = params
        .page_token
        .as_deref()
        .map(decode_governed_list_cursor)
        .transpose()?;
    if let Some(cursor) = &cursor {
        validate_governed_list_cursor(cursor, &visibility_binding, page_size, &params)?;
    }
    let after = cursor.as_ref().map(|cursor| AgentServiceListPosition {
        updated_at: cursor.updated_at,
        task_id: cursor.task_id.clone(),
    });
    let page = context
        .runtime()?
        .list_agent_services(AgentServiceListRequest {
            namespace: context.namespace,
            tenant: context.tenant,
            agent_id: context.agent,
            authentication: context.proof,
            source_context: source.as_ref(),
            context_id: params.context_id.as_deref(),
            status,
            status_timestamp_after: params.status_timestamp_after,
            after: after.as_ref(),
            page_size,
        })
        .await?;
    let total_size = i32::try_from(page.total_size).map_err(|_| AgentRpcFailure::internal())?;
    let next_page_token = if page.has_more {
        let last = page.tasks.last().ok_or_else(AgentRpcFailure::internal)?;
        encode_governed_list_cursor(&GovernedListTasksCursor {
            schema: 1,
            updated_at: last.task.updated_at,
            task_id: last.task.id.clone(),
            visibility_binding,
            page_size,
            context_id: params.context_id.clone(),
            status: params.status.clone(),
            history_length: params.history_length,
            status_timestamp_after: params.status_timestamp_after,
            include_artifacts: params.include_artifacts,
        })?
    } else {
        String::new()
    };
    let tasks = page
        .tasks
        .into_iter()
        .map(|mut observed| {
            if let Some(history_length) = params.history_length
                && observed.task.history.len() > history_length
            {
                observed
                    .task
                    .history
                    .drain(0..observed.task.history.len() - history_length);
            }
            if !params.include_artifacts {
                observed.task.artifacts.clear();
            }
            let confirmed = observed.task.status.state == TaskState::Canceled;
            project_governed_v1_task_with_cancellation(
                &observed.task,
                observed.future_starts_blocked,
                confirmed,
                None,
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok((
        serde_json::json!({
            "tasks": tasks,
            "nextPageToken": next_page_token,
            "pageSize": page_size,
            "totalSize": total_size,
        }),
        None,
    ))
}

async fn cancel_agent_rpc(
    context: &AgentRpcContext<'_>,
    params: &Value,
) -> Result<(Value, Option<String>), AgentRpcFailure> {
    let id = params
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| AgentRpcFailure::invalid("params.id is required"))?;
    let task_id = uuid::Uuid::parse_str(id).map_err(|_| AgentRpcFailure::task_not_found(id))?;
    let source = parse_source_context(context.headers).map_err(AgentRpcFailure::invalid)?;
    let runtime = context.runtime()?;
    let before = runtime
        .observe_agent_service(context.observation(task_id, source.as_ref()))
        .await?;
    if before.task.status.state.is_terminal() {
        if before.task.status.state == TaskState::Canceled {
            return Ok((
                project_governed_v1_task_with_cancellation(&before.task, true, true, None)?,
                None,
            ));
        }
        return Err(AgentRpcFailure::task_not_cancelable(id));
    }
    let receipt =
        Box::pin(runtime.stop_agent_service(context.observation(task_id, source.as_ref()))).await?;
    Ok((
        project_governed_v1_task_with_cancellation(
            &receipt.task,
            true,
            receipt.cancellation_confirmed,
            receipt.provider_abort.as_ref(),
        )?,
        None,
    ))
}

fn extended_agent_card_rpc(
    context: &AgentRpcContext<'_>,
) -> Result<(Value, Option<String>), AgentRpcFailure> {
    let card = context
        .runtime()?
        .agent_service_card(context.namespace, context.tenant, context.agent)
        .map_err(|_| {
            AgentRpcFailure::extended_card_not_configured("the agent card is unavailable")
        })?;
    if !card.capabilities.extended_agent_card {
        return Err(AgentRpcFailure::extended_card_not_configured(
            "the agent does not publish an extended card",
        ));
    }
    Ok((super::a2a_discovery::project_v1_card(&card), None))
}

async fn dispatch_agent_rpc(
    context: &AgentRpcContext<'_>,
    method: &str,
    params: Value,
) -> Result<(Value, Option<String>), AgentRpcFailure> {
    validate_agent_rpc_tenant(&params, context.tenant)?;
    match method {
        "SendMessage" => Box::pin(send_agent_rpc(context, &params)).await,
        "GetTask" => get_agent_rpc(context, &params).await,
        "GetExtendedAgentCard" => extended_agent_card_rpc(context),
        "CancelTask" => Box::pin(cancel_agent_rpc(context, &params)).await,
        "ListTasks" => Box::pin(list_agent_rpc(context, &params)).await,
        "CreateTaskPushNotificationConfig" => {
            create_governed_push_config_rpc(context, &params).await
        }
        "GetTaskPushNotificationConfig" => get_governed_push_config_rpc(context, &params).await,
        "ListTaskPushNotificationConfigs" => list_governed_push_configs_rpc(context, &params).await,
        "DeleteTaskPushNotificationConfig" => {
            delete_governed_push_config_rpc(context, &params).await
        }
        _ => Err(AgentRpcFailure {
            code: -32601,
            message: format!("method '{method}' is not supported"),
        }),
    }
}

#[derive(Debug)]
pub(super) struct ParsedAgentRpc {
    pub(super) id: Value,
    pub(super) method: String,
    pub(super) params: Value,
    pub(super) is_notification: bool,
}

pub(super) fn invalid_agent_rpc_request(id: Value, message: impl Into<String>) -> Response {
    agent_rpc_response(
        agent_rpc_error(
            id,
            AgentRpcFailure {
                code: -32600,
                message: message.into(),
            },
        ),
        None,
    )
}

pub(super) fn parse_agent_rpc(body: &str) -> Result<ParsedAgentRpc, Box<Response>> {
    let parsed: Value = serde_json::from_str(body).map_err(|error| {
        Box::new(agent_rpc_response(
            agent_rpc_error(
                Value::Null,
                AgentRpcFailure {
                    code: -32700,
                    message: format!("parse error: {error}"),
                },
            ),
            None,
        ))
    })?;
    let object = parsed.as_object().ok_or_else(|| {
        Box::new(invalid_agent_rpc_request(
            Value::Null,
            "request must be a JSON object",
        ))
    })?;
    let is_notification = !object.contains_key("id");
    let id = object.get("id").cloned().unwrap_or(Value::Null);
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(Box::new(if is_notification {
            StatusCode::NO_CONTENT.into_response()
        } else {
            invalid_agent_rpc_request(id, "the jsonrpc field must be \"2.0\"")
        }));
    }
    let method = object
        .get("method")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            if is_notification {
                Box::new(StatusCode::NO_CONTENT.into_response())
            } else {
                Box::new(invalid_agent_rpc_request(
                    id.clone(),
                    "missing or non-string method",
                ))
            }
        })?
        .to_owned();
    let params = object
        .get("params")
        .cloned()
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
    Ok(ParsedAgentRpc {
        id,
        method,
        params,
        is_notification,
    })
}

/// Official A2A 1.0 JSON-RPC bound to one operator-qualified agent service.
/// The target is carried by the route and can never be selected from a tenant
/// aggregate card or from model-controlled request data.
pub async fn rpc(
    State(state): State<AppState>,
    Extension(identity): Extension<CallerIdentity>,
    proof: Option<Extension<AuthenticatedExecutionConfiguration>>,
    crate::auth::context::ScopedPath((namespace, tenant, agent)): crate::auth::context::ScopedPath<
        (String, String, String),
    >,
    headers: HeaderMap,
    body: String,
) -> Response {
    if headers
        .get("a2a-version")
        .is_some_and(|value| value != A2A_PROTOCOL_VERSION)
    {
        return agent_rpc_response(
            agent_rpc_error(
                Value::Null,
                AgentRpcFailure {
                    code: -32009,
                    message: format!(
                        "A2A-Version is not supported; this server speaks {A2A_PROTOCOL_VERSION}"
                    ),
                },
            ),
            None,
        );
    }
    let Some(Extension(proof)) = proof else {
        return error(StatusCode::FORBIDDEN, "private_authentication_required");
    };
    let request = match parse_agent_rpc(&body) {
        Ok(request) => request,
        Err(response) => return *response,
    };
    if governed_rpc_requires_management(&request.method, &request.params)
        && !identity.role.has_permission(Permission::OperationsManage)
    {
        return error(
            StatusCode::FORBIDDEN,
            "agent_service_push_requires_operations_manage",
        );
    }
    // Observation remains available to the authenticated original source after
    // role offboarding. Every other method must retain current invocation
    // authority; method-level runtime checks remain authoritative as well.
    if !matches!(request.method.as_str(), "GetTask" | "SubscribeToTask")
        && (!identity.role.has_permission(Permission::Dispatch)
            || !identity.is_authorized(&tenant, &namespace, &format!("agent.{agent}"), "invoke"))
    {
        return error(StatusCode::FORBIDDEN, "agent_service_authority_required");
    }
    if matches!(
        request.method.as_str(),
        "SendMessage" | "SendStreamingMessage"
    ) && let Err((status, body)) =
        super::a2a::enforce_agent_routable(&state, &identity, &namespace, &tenant).await
    {
        return (status, [("a2a-version", A2A_PROTOCOL_VERSION)], body).into_response();
    }
    let context = AgentRpcContext {
        state: &state,
        proof: &proof,
        namespace: &namespace,
        tenant: &tenant,
        agent: &agent,
        headers: &headers,
    };
    if matches!(
        request.method.as_str(),
        "SendStreamingMessage" | "SubscribeToTask"
    ) {
        return Box::pin(handle_agent_streaming_rpc(&context, request)).await;
    }
    let outcome = Box::pin(dispatch_agent_rpc(
        &context,
        &request.method,
        request.params,
    ))
    .await;
    if request.is_notification {
        return StatusCode::NO_CONTENT.into_response();
    }
    match outcome {
        Ok((result, source)) => {
            agent_rpc_response(agent_rpc_success(request.id, result), source.as_deref())
        }
        Err(failure) => agent_rpc_response(agent_rpc_error(request.id, failure), None),
    }
}
