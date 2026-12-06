use super::*;

/// JSON-RPC params for `tasks/pushNotificationConfig/set`. The inner
/// `push_notification_config` body matches the spec's
/// `PushNotificationConfig` shape (`id` optional) and is delegated to
/// the shared `SetPushConfigInput` in `a2a_push`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PushConfigSetParams {
    task_id: String,
    push_notification_config: super::a2a_push::SetPushConfigInput,
}

/// JSON-RPC params for `tasks/pushNotificationConfig/{get, delete}`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PushConfigIdParams {
    task_id: String,
    push_notification_config_id: String,
}

/// JSON-RPC params for `tasks/pushNotificationConfig/list`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PushConfigListParams {
    task_id: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct V1PushAuthentication {
    scheme: String,
    #[serde(default)]
    credentials: Option<String>,
    #[serde(default)]
    credentials_ref: Option<acteon_core::SecretRef>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct V1PushConfigInput {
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
    authentication: Option<V1PushAuthentication>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct V1InlinePushConfig {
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
    authentication: Option<V1PushAuthentication>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct V1PushConfigIdParams {
    #[serde(default)]
    tenant: Option<String>,
    task_id: String,
    id: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct V1PushConfigListParams {
    #[serde(default)]
    tenant: Option<String>,
    task_id: String,
    #[serde(default)]
    page_size: Option<usize>,
    #[serde(default)]
    page_token: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct V1PushConfigCursor {
    task_id: String,
    last_id: String,
}

pub(super) fn validate_v1_tenant(tenant: Option<&str>, _scope: &TaskScope) -> Result<(), A2aError> {
    if tenant.is_some() {
        return Err(A2aError::invalid_params(
            "tenant is derived from the authenticated credential",
        ));
    }
    Ok(())
}

pub(super) fn validate_v1_params_tenant(
    params: &Value,
    _scope: &TaskScope,
) -> Result<(), A2aError> {
    if ["tenant", "namespace", "scope", "tenant_scope"]
        .iter()
        .any(|key| params.get(*key).is_some())
    {
        return Err(A2aError::invalid_params(
            "tenant and namespace are derived from the authenticated credential",
        ));
    }
    Ok(())
}

pub(super) fn project_v1_push_config(
    config: &acteon_core::TaskPushNotificationConfig,
) -> Result<Value, A2aError> {
    let authentication = match &config.authentication {
        None => None,
        Some(authentication) if authentication.schemes.len() == 1 => {
            let mut value = serde_json::json!({
                "scheme": authentication.schemes[0],
            });
            if let Some(credentials) = &authentication.credentials {
                value["credentials"] = Value::String(credentials.clone());
            }
            if let Some(credentials_ref) = &authentication.credentials_ref {
                value["credentialsRef"] = serde_json::to_value(credentials_ref)
                    .map_err(|_| A2aError::internal("internal error"))?;
            }
            Some(value)
        }
        Some(_) => return Err(A2aError::internal("internal error")),
    };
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
            serde_json::to_value(token_ref).map_err(|_| A2aError::internal("internal error"))?;
    }
    if let Some(authentication) = authentication {
        value["authentication"] = authentication;
    }
    Ok(value)
}

pub(super) fn v1_push_input(input: V1PushConfigInput) -> super::a2a_push::SetPushConfigInput {
    super::a2a_push::SetPushConfigInput {
        id: input.id.filter(|id| !id.is_empty()),
        url: input.url,
        token: input.token,
        token_ref: input.token_ref,
        authentication: input.authentication.map(|authentication| {
            acteon_core::PushAuthentication {
                schemes: vec![authentication.scheme],
                credentials: authentication.credentials,
                credentials_ref: authentication.credentials_ref,
            }
        }),
    }
}

pub(super) fn v1_inline_push_input(
    params: &Value,
    scope: &TaskScope,
) -> Result<Option<super::a2a_push::SetPushConfigInput>, A2aError> {
    let Some(value) = params.pointer("/configuration/taskPushNotificationConfig") else {
        return Ok(None);
    };
    let input = serde_json::from_value::<V1InlinePushConfig>(value.clone())
        .map_err(|e| A2aError::invalid_params(format!("invalid push configuration: {e}")))?;
    validate_v1_tenant(input.tenant.as_deref(), scope)?;
    if input
        .task_id
        .as_deref()
        .is_some_and(|task_id| !task_id.is_empty())
    {
        return Err(A2aError::invalid_params(
            "an inline push configuration taskId must be empty",
        ));
    }
    if input
        .authentication
        .as_ref()
        .is_some_and(|authentication| authentication.scheme.is_empty())
    {
        return Err(A2aError::invalid_params(
            "authentication.scheme must not be empty",
        ));
    }
    Ok(Some(super::a2a_push::SetPushConfigInput {
        id: input.id.filter(|id| !id.is_empty()),
        url: input.url,
        token: input.token,
        token_ref: input.token_ref,
        authentication: input.authentication.map(|authentication| {
            acteon_core::PushAuthentication {
                schemes: vec![authentication.scheme],
                credentials: authentication.credentials,
                credentials_ref: authentication.credentials_ref,
            }
        }),
    }))
}

pub(super) async fn ensure_v1_push_supported(
    state: &AppState,
    scope: &TaskScope,
) -> Result<(), A2aError> {
    match super::a2a_discovery::resolve_tenant_card(state, &scope.namespace, &scope.tenant).await {
        Ok(Some(card)) if card.capabilities.push_notifications => Ok(()),
        Ok(_) => Err(A2aError::new(
            PUSH_NOTIFICATION_NOT_SUPPORTED,
            "push notifications are not supported",
        )),
        Err(_) => Err(A2aError::internal("internal error")),
    }
}

pub(super) async fn ensure_v1_streaming_supported(
    state: &AppState,
    scope: &TaskScope,
) -> Result<(), A2aError> {
    match super::a2a_discovery::resolve_tenant_card(state, &scope.namespace, &scope.tenant).await {
        Ok(Some(card)) if card.capabilities.streaming => Ok(()),
        Ok(_) => Err(A2aError::new(
            UNSUPPORTED_OPERATION,
            "streaming is not supported by this agent",
        )),
        Err(_) => Err(A2aError::internal("internal error")),
    }
}

pub(super) fn validate_inline_push_before_task(
    scope: &TaskScope,
    input: &super::a2a_push::SetPushConfigInput,
) -> Result<(), A2aError> {
    let mut config = acteon_core::TaskPushNotificationConfig::new(
        input.id.as_deref().unwrap_or("pending-config"),
        "pending-task",
        &scope.namespace,
        &scope.tenant,
        &input.url,
    );
    config.token.clone_from(&input.token);
    config.authentication.clone_from(&input.authentication);
    config
        .validate()
        .map_err(|error| A2aError::invalid_params(error.to_string()))?;
    super::a2a_ssrf::check_url_literal(&config.url)
        .map_err(|error| A2aError::invalid_params(format!("push url rejected: {error}")))
}

pub(super) async fn method_push_config_set(
    state: &AppState,
    scope: &TaskScope,
    params: PushConfigSetParams,
) -> Result<acteon_core::TaskPushNotificationConfig, A2aError> {
    super::a2a_push::save_config(
        state,
        scope,
        &params.task_id,
        params.push_notification_config,
    )
    .await
    .map_err(push_err_to_a2a)
}

pub(super) async fn method_push_config_get(
    state: &AppState,
    scope: &TaskScope,
    params: PushConfigIdParams,
) -> Result<acteon_core::TaskPushNotificationConfig, A2aError> {
    super::a2a_push::load_config(
        state,
        scope,
        &params.task_id,
        &params.push_notification_config_id,
    )
    .await
    .map_err(push_err_to_a2a)
}

pub(super) async fn method_push_config_list(
    state: &AppState,
    scope: &TaskScope,
    params: PushConfigListParams,
) -> Result<Vec<acteon_core::TaskPushNotificationConfig>, A2aError> {
    super::a2a_push::list_configs(state, scope, &params.task_id)
        .await
        .map_err(push_err_to_a2a)
}

pub(super) async fn method_push_config_delete(
    state: &AppState,
    scope: &TaskScope,
    params: PushConfigIdParams,
) -> Result<(), A2aError> {
    super::a2a_push::delete_config(
        state,
        scope,
        &params.task_id,
        &params.push_notification_config_id,
    )
    .await
    .map_err(push_err_to_a2a)
}

pub(super) async fn method_push_config_create_v1(
    state: &AppState,
    scope: &TaskScope,
    params: V1PushConfigInput,
) -> Result<Value, A2aError> {
    ensure_v1_push_supported(state, scope).await?;
    validate_v1_tenant(params.tenant.as_deref(), scope)?;
    if params.task_id.is_empty() {
        return Err(A2aError::invalid_params("taskId must not be empty"));
    }
    if params
        .authentication
        .as_ref()
        .is_some_and(|authentication| authentication.scheme.is_empty())
    {
        return Err(A2aError::invalid_params(
            "authentication.scheme must not be empty",
        ));
    }
    let task_id = params.task_id.clone();
    let config = super::a2a_push::save_config(state, scope, &task_id, v1_push_input(params))
        .await
        .map_err(push_err_to_a2a)?;
    project_v1_push_config(&config)
}

pub(super) async fn method_push_config_get_v1(
    state: &AppState,
    scope: &TaskScope,
    params: V1PushConfigIdParams,
) -> Result<Value, A2aError> {
    ensure_v1_push_supported(state, scope).await?;
    validate_v1_tenant(params.tenant.as_deref(), scope)?;
    if params.task_id.is_empty() || params.id.is_empty() {
        return Err(A2aError::invalid_params("taskId and id must not be empty"));
    }
    let config = super::a2a_push::load_config(state, scope, &params.task_id, &params.id)
        .await
        .map_err(push_err_to_a2a)?;
    project_v1_push_config(&config)
}

pub(super) async fn method_push_config_list_v1(
    state: &AppState,
    scope: &TaskScope,
    params: V1PushConfigListParams,
) -> Result<Value, A2aError> {
    ensure_v1_push_supported(state, scope).await?;
    validate_v1_tenant(params.tenant.as_deref(), scope)?;
    if params.task_id.is_empty() {
        return Err(A2aError::invalid_params("taskId must not be empty"));
    }
    let page_size = params.page_size.unwrap_or(50);
    if !(1..=100).contains(&page_size) {
        return Err(A2aError::invalid_params(
            "pageSize must be between 1 and 100",
        ));
    }
    let cursor = params
        .page_token
        .as_deref()
        .map(|token| {
            URL_SAFE_NO_PAD
                .decode(token)
                .map_err(|_| A2aError::invalid_params("invalid pageToken"))
                .and_then(|bytes| {
                    serde_json::from_slice::<V1PushConfigCursor>(&bytes)
                        .map_err(|_| A2aError::invalid_params("invalid pageToken"))
                })
        })
        .transpose()?;
    if cursor
        .as_ref()
        .is_some_and(|cursor| cursor.task_id != params.task_id)
    {
        return Err(A2aError::invalid_params(
            "pageToken does not match the requested task",
        ));
    }
    let mut configs = super::a2a_push::list_configs(state, scope, &params.task_id)
        .await
        .map_err(push_err_to_a2a)?;
    configs.sort_by(|left, right| left.id.cmp(&right.id));
    if let Some(cursor) = &cursor {
        configs.retain(|config| config.id > cursor.last_id);
    }
    let has_more = configs.len() > page_size;
    configs.truncate(page_size);
    let projected = configs
        .iter()
        .map(project_v1_push_config)
        .collect::<Result<Vec<_>, _>>()?;
    let next_page_token = if has_more {
        let cursor = V1PushConfigCursor {
            task_id: params.task_id,
            last_id: configs
                .last()
                .expect("a page with more results contains at least one config")
                .id
                .clone(),
        };
        URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&cursor).map_err(|_| A2aError::internal("internal error"))?)
    } else {
        String::new()
    };
    Ok(serde_json::json!({
        "configs": projected,
        "nextPageToken": next_page_token,
    }))
}

pub(super) async fn method_push_config_delete_v1(
    state: &AppState,
    scope: &TaskScope,
    params: V1PushConfigIdParams,
) -> Result<Value, A2aError> {
    ensure_v1_push_supported(state, scope).await?;
    validate_v1_tenant(params.tenant.as_deref(), scope)?;
    if params.task_id.is_empty() || params.id.is_empty() {
        return Err(A2aError::invalid_params("taskId and id must not be empty"));
    }
    match super::a2a_push::delete_config(state, scope, &params.task_id, &params.id).await {
        Ok(()) | Err(super::a2a_push::PushConfigError::ConfigNotFound { .. }) => {}
        Err(error) => return Err(push_err_to_a2a(error)),
    }
    Ok(serde_json::json!({}))
}

/// Translate the helper's typed error into the JSON-RPC error model.
/// `ConfigNotFound` re-uses `TASK_NOT_FOUND` (-32001) — A2A does not
/// define a separate code for a missing sub-resource, and a sentinel
/// "resource missing" code is the closest fit.
pub(super) fn push_err_to_a2a(e: super::a2a_push::PushConfigError) -> A2aError {
    use super::a2a_push::PushConfigError;
    match e {
        PushConfigError::TaskNotFound(id) => A2aError::task_not_found(&id),
        PushConfigError::ConfigNotFound { task_id, config_id } => A2aError::new(
            TASK_NOT_FOUND,
            format!("push config '{config_id}' not found on task '{task_id}'"),
        ),
        PushConfigError::Invalid(msg) => A2aError::invalid_params(msg),
        PushConfigError::Internal => A2aError::internal("internal error"),
    }
}
