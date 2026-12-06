use super::rpc::*;
use super::*;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GovernedPushAuthentication {
    scheme: String,
    #[serde(default)]
    credentials: Option<String>,
    #[serde(default)]
    credentials_ref: Option<acteon_core::SecretRef>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GovernedPushConfigInput {
    #[serde(default)]
    tenant: Option<String>,
    #[serde(default)]
    id: Option<String>,
    task_id: String,
    url: String,
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    token_ref: Option<acteon_core::SecretRef>,
    #[serde(default)]
    authentication: Option<GovernedPushAuthentication>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GovernedInlinePushConfig {
    #[serde(default)]
    tenant: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    task_id: Option<String>,
    url: String,
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    token_ref: Option<acteon_core::SecretRef>,
    #[serde(default)]
    authentication: Option<GovernedPushAuthentication>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GovernedPushConfigIdParams {
    #[serde(default)]
    tenant: Option<String>,
    task_id: String,
    id: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GovernedPushConfigListParams {
    #[serde(default)]
    tenant: Option<String>,
    task_id: String,
    #[serde(default)]
    page_size: Option<usize>,
    #[serde(default)]
    page_token: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GovernedPushConfigCursor {
    schema: u32,
    task_id: String,
    page_size: usize,
    last_id: String,
    visibility_binding: String,
}

fn ensure_governed_push_supported(context: &AgentRpcContext<'_>) -> Result<(), AgentRpcFailure> {
    let card =
        context
            .runtime()?
            .agent_service_card(context.namespace, context.tenant, context.agent)?;
    if !card.capabilities.push_notifications {
        return Err(AgentRpcFailure::push_not_supported(
            "the selected agent does not publish push notification support",
        ));
    }
    Ok(())
}

fn validate_governed_push_tenant(
    tenant: Option<&str>,
    context: &AgentRpcContext<'_>,
) -> Result<(), AgentRpcFailure> {
    if tenant.is_some_and(|tenant| !tenant.is_empty() && tenant != context.tenant) {
        return Err(AgentRpcFailure::invalid(
            "tenant does not match the selected agent interface",
        ));
    }
    Ok(())
}

fn governed_push_input(
    id: Option<String>,
    url: String,
    token: Option<String>,
    token_ref: Option<acteon_core::SecretRef>,
    authentication: Option<GovernedPushAuthentication>,
) -> Result<super::a2a_push::SetPushConfigInput, AgentRpcFailure> {
    if authentication
        .as_ref()
        .is_some_and(|authentication| authentication.scheme.trim().is_empty())
    {
        return Err(AgentRpcFailure::invalid(
            "authentication.scheme must not be empty",
        ));
    }
    Ok(super::a2a_push::SetPushConfigInput {
        id: id.filter(|id| !id.is_empty()),
        url,
        token,
        token_ref,
        authentication: authentication.map(|authentication| PushAuthentication {
            schemes: vec![authentication.scheme],
            credentials: authentication.credentials,
            credentials_ref: authentication.credentials_ref,
        }),
    })
}

fn project_governed_push_config(
    config: &TaskPushNotificationConfig,
) -> Result<Value, AgentRpcFailure> {
    let mut value = serde_json::json!({
        "id": config.id,
        "taskId": config.task_id,
        "url": config.url,
    });
    if let Some(token) = &config.token {
        value["token"] = Value::String(token.clone());
    }
    if let Some(token_ref) = &config.token_ref {
        value["tokenRef"] =
            serde_json::to_value(token_ref).map_err(|_| AgentRpcFailure::internal())?;
    }
    if let Some(authentication) = &config.authentication {
        let [scheme] = authentication.schemes.as_slice() else {
            return Err(AgentRpcFailure::internal());
        };
        let mut authentication_value = serde_json::json!({"scheme": scheme});
        if let Some(credentials) = &authentication.credentials {
            authentication_value["credentials"] = Value::String(credentials.clone());
        }
        if let Some(credentials_ref) = &authentication.credentials_ref {
            authentication_value["credentialsRef"] =
                serde_json::to_value(credentials_ref).map_err(|_| AgentRpcFailure::internal())?;
        }
        value["authentication"] = authentication_value;
    }
    Ok(value)
}

pub(super) fn governed_push_error(error: super::a2a_push::PushConfigError) -> AgentRpcFailure {
    match error {
        super::a2a_push::PushConfigError::TaskNotFound(task_id) => {
            AgentRpcFailure::task_not_found(&task_id)
        }
        super::a2a_push::PushConfigError::ConfigNotFound { config_id, .. } => {
            AgentRpcFailure::task_not_found(&config_id)
        }
        super::a2a_push::PushConfigError::Invalid(message) => AgentRpcFailure::invalid(message),
        super::a2a_push::PushConfigError::Internal => AgentRpcFailure::internal(),
    }
}

async fn authorize_governed_push_task(
    context: &AgentRpcContext<'_>,
    task_id: &str,
) -> Result<Option<ExecutionContextReference>, AgentRpcFailure> {
    let parsed =
        uuid::Uuid::parse_str(task_id).map_err(|_| AgentRpcFailure::task_not_found(task_id))?;
    let source = parse_source_context(context.headers).map_err(AgentRpcFailure::invalid)?;
    context
        .runtime()?
        .observe_agent_service(context.observation(parsed, source.as_ref()))
        .await?;
    Ok(source)
}

pub(super) fn governed_inline_push_input(
    context: &AgentRpcContext<'_>,
    params: &Value,
) -> Result<Option<super::a2a_push::SetPushConfigInput>, AgentRpcFailure> {
    let Some(value) = params.pointer("/configuration/taskPushNotificationConfig") else {
        return Ok(None);
    };
    ensure_governed_push_supported(context)?;
    let input: GovernedInlinePushConfig =
        serde_json::from_value(value.clone()).map_err(|error| {
            AgentRpcFailure::invalid(format!("invalid inline push configuration: {error}"))
        })?;
    validate_governed_push_tenant(input.tenant.as_deref(), context)?;
    if input
        .task_id
        .as_deref()
        .is_some_and(|task_id| !task_id.is_empty())
    {
        return Err(AgentRpcFailure::invalid(
            "an inline push configuration taskId must be empty",
        ));
    }
    let converted = governed_push_input(
        input.id,
        input.url,
        input.token,
        input.token_ref,
        input.authentication,
    )?;
    let mut candidate = TaskPushNotificationConfig::new(
        converted.id.as_deref().unwrap_or("pending-config"),
        "pending-task",
        context.namespace,
        context.tenant,
        &converted.url,
    );
    candidate.token.clone_from(&converted.token);
    candidate.token_ref.clone_from(&converted.token_ref);
    candidate
        .authentication
        .clone_from(&converted.authentication);
    candidate
        .validate()
        .map_err(|error| AgentRpcFailure::invalid(error.to_string()))?;
    super::a2a_ssrf::check_url_literal(&candidate.url)
        .map_err(|error| AgentRpcFailure::invalid(format!("push url rejected: {error}")))?;
    Ok(Some(converted))
}

pub(super) async fn create_governed_push_config_rpc(
    context: &AgentRpcContext<'_>,
    params: &Value,
) -> Result<(Value, Option<String>), AgentRpcFailure> {
    ensure_governed_push_supported(context)?;
    let params: GovernedPushConfigInput = serde_json::from_value(params.clone())
        .map_err(|error| AgentRpcFailure::invalid(format!("invalid push config: {error}")))?;
    validate_governed_push_tenant(params.tenant.as_deref(), context)?;
    if params.task_id.is_empty() {
        return Err(AgentRpcFailure::invalid("taskId must not be empty"));
    }
    authorize_governed_push_task(context, &params.task_id).await?;
    let input = governed_push_input(
        params.id,
        params.url,
        params.token,
        params.token_ref,
        params.authentication,
    )?;
    let scope = TaskScope::new(context.namespace, context.tenant);
    let config =
        super::a2a_push::save_authorized_config(context.state, &scope, &params.task_id, input)
            .await
            .map_err(governed_push_error)?;
    Ok((project_governed_push_config(&config)?, None))
}

pub(super) async fn get_governed_push_config_rpc(
    context: &AgentRpcContext<'_>,
    params: &Value,
) -> Result<(Value, Option<String>), AgentRpcFailure> {
    ensure_governed_push_supported(context)?;
    let params: GovernedPushConfigIdParams = serde_json::from_value(params.clone())
        .map_err(|error| AgentRpcFailure::invalid(format!("invalid push config query: {error}")))?;
    validate_governed_push_tenant(params.tenant.as_deref(), context)?;
    if params.task_id.is_empty() || params.id.is_empty() {
        return Err(AgentRpcFailure::invalid("taskId and id must not be empty"));
    }
    authorize_governed_push_task(context, &params.task_id).await?;
    let scope = TaskScope::new(context.namespace, context.tenant);
    let config =
        super::a2a_push::load_authorized_config(context.state, &scope, &params.task_id, &params.id)
            .await
            .map_err(governed_push_error)?;
    Ok((project_governed_push_config(&config)?, None))
}

pub(super) async fn list_governed_push_configs_rpc(
    context: &AgentRpcContext<'_>,
    params: &Value,
) -> Result<(Value, Option<String>), AgentRpcFailure> {
    ensure_governed_push_supported(context)?;
    let params: GovernedPushConfigListParams = serde_json::from_value(params.clone())
        .map_err(|error| AgentRpcFailure::invalid(format!("invalid push config query: {error}")))?;
    validate_governed_push_tenant(params.tenant.as_deref(), context)?;
    if params.task_id.is_empty() {
        return Err(AgentRpcFailure::invalid("taskId must not be empty"));
    }
    let page_size = params.page_size.unwrap_or(50);
    if !(1..=100).contains(&page_size) {
        return Err(AgentRpcFailure::invalid(
            "pageSize must be between 1 and 100",
        ));
    }
    let source = authorize_governed_push_task(context, &params.task_id).await?;
    let visibility_binding = governed_list_visibility_binding(context, source.as_ref())?;
    let cursor = params
        .page_token
        .as_deref()
        .map(|token| {
            if token.len() > 8192 {
                return Err(AgentRpcFailure::invalid("invalid pageToken"));
            }
            URL_SAFE_NO_PAD
                .decode(token)
                .map_err(|_| AgentRpcFailure::invalid("invalid pageToken"))
                .and_then(|bytes| {
                    serde_json::from_slice::<GovernedPushConfigCursor>(&bytes)
                        .map_err(|_| AgentRpcFailure::invalid("invalid pageToken"))
                })
        })
        .transpose()?;
    if cursor.as_ref().is_some_and(|cursor| {
        cursor.schema != 1
            || cursor.task_id != params.task_id
            || cursor.page_size != page_size
            || cursor.visibility_binding != visibility_binding
    }) {
        return Err(AgentRpcFailure::invalid(
            "pageToken does not match the current caller, task, or page size",
        ));
    }
    let scope = TaskScope::new(context.namespace, context.tenant);
    let mut configs =
        super::a2a_push::list_authorized_configs(context.state, &scope, &params.task_id)
            .await
            .map_err(governed_push_error)?;
    configs.sort_by(|left, right| left.id.cmp(&right.id));
    if let Some(cursor) = &cursor {
        configs.retain(|config| config.id > cursor.last_id);
    }
    let has_more = configs.len() > page_size;
    configs.truncate(page_size);
    let projected = configs
        .iter()
        .map(project_governed_push_config)
        .collect::<Result<Vec<_>, _>>()?;
    let next_page_token = if has_more {
        let cursor = GovernedPushConfigCursor {
            schema: 1,
            task_id: params.task_id,
            page_size,
            last_id: configs
                .last()
                .ok_or_else(AgentRpcFailure::internal)?
                .id
                .clone(),
            visibility_binding,
        };
        URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&cursor).map_err(|_| AgentRpcFailure::internal())?)
    } else {
        String::new()
    };
    Ok((
        serde_json::json!({"configs": projected, "nextPageToken": next_page_token}),
        None,
    ))
}

pub(super) async fn delete_governed_push_config_rpc(
    context: &AgentRpcContext<'_>,
    params: &Value,
) -> Result<(Value, Option<String>), AgentRpcFailure> {
    ensure_governed_push_supported(context)?;
    let params: GovernedPushConfigIdParams = serde_json::from_value(params.clone())
        .map_err(|error| AgentRpcFailure::invalid(format!("invalid push config query: {error}")))?;
    validate_governed_push_tenant(params.tenant.as_deref(), context)?;
    if params.task_id.is_empty() || params.id.is_empty() {
        return Err(AgentRpcFailure::invalid("taskId and id must not be empty"));
    }
    authorize_governed_push_task(context, &params.task_id).await?;
    let scope = TaskScope::new(context.namespace, context.tenant);
    match super::a2a_push::delete_authorized_config(
        context.state,
        &scope,
        &params.task_id,
        &params.id,
    )
    .await
    {
        Ok(()) | Err(super::a2a_push::PushConfigError::ConfigNotFound { .. }) => {}
        Err(error) => return Err(governed_push_error(error)),
    }
    Ok((serde_json::json!({}), None))
}
