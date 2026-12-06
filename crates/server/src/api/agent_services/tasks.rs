use super::*;

#[utoipa::path(
    post, path = "/a2a/agents/{agent}/v1/message:send", tag = "Governance",
    params(("agent" = String, Path),
        ("x-acteon-execution-context" = Option<String>, Header, description = "URL-safe base64 encoded parent execution-context reference; requires matching private caller authentication"),
        ("x-acteon-execution-permits" = Option<String>, Header, description = "JSON array of the parent context's explicit permit references; required with x-acteon-execution-context")),
    request_body = AgentMessageSend,
    responses((status = 200, body = acteon_core::Task, description = "Durably accepted task; acceptance is not provider execution"),
        (status = 400, description = "Invalid message or unsupported A2A version"), (status = 403, description = "Original service authority required"),
        (status = 404, description = "Service unavailable"), (status = 409, description = "Accepted input or authority conflict"), (status = 429, description = "Capacity or budget exhausted"), (status = 503, description = "Service runtime unavailable"))
)]
pub async fn message_send(
    State(state): State<AppState>,
    Extension(identity): Extension<CallerIdentity>,
    proof: Option<Extension<AuthenticatedExecutionConfiguration>>,
    crate::auth::context::ScopedPath((namespace, tenant, agent)): crate::auth::context::ScopedPath<
        (String, String, String),
    >,
    headers: HeaderMap,
    Json(request): Json<AgentMessageSend>,
) -> Response {
    if headers
        .get("a2a-version")
        .is_some_and(|v| v != A2A_PROTOCOL_VERSION)
    {
        return error(StatusCode::BAD_REQUEST, "unsupported_a2a_version");
    }
    if !identity.role.has_permission(Permission::Dispatch)
        || !identity.is_authorized(&tenant, &namespace, &format!("agent.{agent}"), "invoke")
    {
        return error(StatusCode::FORBIDDEN, "agent_service_authority_required");
    }
    let Some(Extension(proof)) = proof else {
        return error(StatusCode::FORBIDDEN, "private_authentication_required");
    };
    let (Some(runtime), Some(authentication)) = (&state.execution_authority, &state.auth) else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "agent_services_unavailable",
        );
    };
    let parent_input = match parse_parent(&headers) {
        Ok(parent) => parent,
        Err(code) => return error(StatusCode::BAD_REQUEST, code),
    };
    let parent = parent_input
        .as_ref()
        .map(|(context, permits)| AgentServiceParent { context, permits });
    match Box::pin(runtime.accept_agent_service(AgentServiceRequest {
        namespace: &namespace,
        tenant: &tenant,
        agent_id: &agent,
        message: &request.message,
        authentication: &proof,
        auth_provider: authentication,
        parent,
        initial_push_configs: &[],
    }))
    .await
    {
        Ok(accepted) => {
            let Ok(source) = serde_json::to_vec(&accepted.source_context) else {
                return error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "source_context_unavailable",
                );
            };
            let cursor = super::a2a::task_cursor(accepted.task_version, None);
            (
                StatusCode::OK,
                [
                    ("a2a-version", A2A_PROTOCOL_VERSION.to_string()),
                    ("cache-control", "no-store".to_string()),
                    (SOURCE_CONTEXT_HEADER, URL_SAFE_NO_PAD.encode(source)),
                    ("etag", cursor),
                ],
                Json(accepted.task),
            )
                .into_response()
        }
        Err(cause) => service_error(cause),
    }
}

pub(super) fn parse_execution_context(
    headers: &HeaderMap,
) -> Result<Option<acteon_core::ExecutionContextReference>, &'static str> {
    let values: Vec<_> = headers.get_all(EXECUTION_CONTEXT_HEADER).iter().collect();
    if values.is_empty() {
        return Ok(None);
    }
    if values.len() != 1 || values[0].as_bytes().len() > 8192 {
        return Err("invalid_execution_context");
    }
    values[0]
        .to_str()
        .ok()
        .and_then(|value| URL_SAFE_NO_PAD.decode(value).ok())
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .map(Some)
        .ok_or("invalid_execution_context")
}

pub(super) fn parse_parent(
    headers: &HeaderMap,
) -> Result<
    Option<(
        acteon_core::ExecutionContextReference,
        Vec<acteon_governance::permit::PermitReference>,
    )>,
    &'static str,
> {
    let context = parse_execution_context(headers)?;
    if context.is_none() && headers.contains_key("x-acteon-execution-permits") {
        return Err("execution_context_required");
    }
    let permits = super::dispatch::execution_permits(headers, true, context.is_some())
        .map_err(|_| "invalid_execution_permits")?;
    match context {
        Some(_) if permits.is_empty() => Err("invalid_execution_permits"),
        Some(context) => Ok(Some((context, permits))),
        None => Ok(None),
    }
}

#[utoipa::path(
    get, path = "/a2a/agents/{agent}/v1/tasks/{id}", tag = "Governance",
    params(("agent" = String, Path),
        ("id" = String, Path), ("x-acteon-agent-source-context" = Option<String>, Header, description = "Exact source context returned by admission; mandatory for agent requesters")),
    responses((status = 200, body = acteon_core::Task), (status = 403, description = "Private authentication required"),
        (status = 404, description = "Task unavailable to this requester"), (status = 503, description = "Runtime unavailable"))
)]
pub async fn task_get(
    State(state): State<AppState>,
    proof: Option<Extension<AuthenticatedExecutionConfiguration>>,
    crate::auth::context::ScopedPath((namespace, tenant, agent, task_id)): crate::auth::context::ScopedPath<(String, String, String, uuid::Uuid)>,
    headers: HeaderMap,
) -> Response {
    let Some(Extension(proof)) = proof else {
        return error(StatusCode::FORBIDDEN, "private_authentication_required");
    };
    if headers
        .get("a2a-version")
        .is_some_and(|v| v != A2A_PROTOCOL_VERSION)
    {
        return error(StatusCode::BAD_REQUEST, "unsupported_a2a_version");
    }
    let source = match parse_source_context(&headers) {
        Ok(source) => source,
        Err(code) => return error(StatusCode::BAD_REQUEST, code),
    };
    let Some(runtime) = &state.execution_authority else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "agent_services_unavailable",
        );
    };
    match runtime
        .observe_agent_service(AgentServiceObservation {
            namespace: &namespace,
            tenant: &tenant,
            agent_id: &agent,
            task_id,
            authentication: &proof,
            source_context: source.as_ref(),
        })
        .await
    {
        Ok(observed) => {
            let cursor = super::a2a::task_cursor(observed.task_version, None);
            if headers
                .get(axum::http::header::IF_NONE_MATCH)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value == cursor)
            {
                return (
                    StatusCode::NOT_MODIFIED,
                    [
                        ("a2a-version", A2A_PROTOCOL_VERSION.to_string()),
                        ("cache-control", "no-store".to_string()),
                        ("etag", cursor),
                    ],
                )
                    .into_response();
            }
            (
                StatusCode::OK,
                [
                    ("a2a-version", A2A_PROTOCOL_VERSION.to_string()),
                    ("cache-control", "no-store".to_string()),
                    ("etag", cursor),
                ],
                Json(observed.task),
            )
                .into_response()
        }
        Err(cause) => service_error(cause),
    }
}

#[utoipa::path(
    post, path = "/a2a/agents/{agent}/v1/tasks/{id}/message:send", tag = "Governance",
    params(("agent" = String, Path),
        ("id" = String, Path), ("x-acteon-agent-source-context" = Option<String>, Header, description = "Exact source context returned by admission; mandatory for agent requesters")),
    request_body = AgentMessageSend,
    responses((status = 200, body = acteon_core::Task, description = "Task after durable response registration and governed continuation admission"),
        (status = 400, description = "Invalid response or challenge binding"), (status = 403, description = "Private authentication required"),
        (status = 404, description = "Task unavailable to this requester"), (status = 409, description = "Response conflicts with durable task state"),
        (status = 429, description = "Continuation budget or capacity exhausted"), (status = 503, description = "Runtime unavailable"))
)]
pub async fn task_continue(
    State(state): State<AppState>,
    proof: Option<Extension<AuthenticatedExecutionConfiguration>>,
    crate::auth::context::ScopedPath((namespace, tenant, agent, task_id)): crate::auth::context::ScopedPath<(String, String, String, uuid::Uuid)>,
    headers: HeaderMap,
    Json(request): Json<AgentMessageSend>,
) -> Response {
    let Some(Extension(proof)) = proof else {
        return error(StatusCode::FORBIDDEN, "private_authentication_required");
    };
    if headers
        .get("a2a-version")
        .is_some_and(|value| value != A2A_PROTOCOL_VERSION)
    {
        return error(StatusCode::BAD_REQUEST, "unsupported_a2a_version");
    }
    let source = match parse_source_context(&headers) {
        Ok(source) => source,
        Err(code) => return error(StatusCode::BAD_REQUEST, code),
    };
    let Some(challenge_id) = request
        .message
        .metadata
        .get(acteon_core::TASK_CHALLENGE_ID_METADATA_KEY)
        .and_then(serde_json::Value::as_str)
    else {
        return error(StatusCode::BAD_REQUEST, "invalid_agent_service_request");
    };
    let Some(runtime) = &state.execution_authority else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "agent_services_unavailable",
        );
    };
    if let Some(expected) = headers.get(axum::http::header::IF_MATCH) {
        let Ok(expected) = expected.to_str() else {
            return error(StatusCode::BAD_REQUEST, "invalid_task_cursor");
        };
        let observed = runtime
            .observe_agent_service(AgentServiceObservation {
                namespace: &namespace,
                tenant: &tenant,
                agent_id: &agent,
                task_id,
                authentication: &proof,
                source_context: source.as_ref(),
            })
            .await;
        let observed = match observed {
            Ok(observed) => observed,
            Err(cause) => return service_error(cause),
        };
        if expected != super::a2a::task_cursor(observed.task_version, None) {
            return error(StatusCode::CONFLICT, "task_cursor_changed");
        }
    }
    match runtime
        .continue_agent_service(AgentServiceContinuation {
            observation: AgentServiceObservation {
                namespace: &namespace,
                tenant: &tenant,
                agent_id: &agent,
                task_id,
                authentication: &proof,
                source_context: source.as_ref(),
            },
            challenge_id,
            response: &request.message,
        })
        .await
    {
        Ok(observed) => (
            StatusCode::OK,
            [
                ("a2a-version", A2A_PROTOCOL_VERSION.to_string()),
                ("cache-control", "no-store".to_string()),
                ("etag", super::a2a::task_cursor(observed.task_version, None)),
            ],
            Json(observed.task),
        )
            .into_response(),
        Err(cause) => service_error(cause),
    }
}

#[utoipa::path(
    post, path = "/a2a/agents/{agent}/v1/tasks/{id}/authorization:request", tag = "Governance",
    params(("agent" = String, Path), ("id" = String, Path)),
    request_body = AgentAuthorizationOpen,
    responses((status = 200, body = acteon_core::Task, description = "Task paused on the host-bound authorization profile"),
        (status = 400, description = "Invalid opaque authorization request"), (status = 403, description = "Configured recipient authentication required"),
        (status = 404, description = "Task unavailable to this recipient"), (status = 409, description = "Task state changed"),
        (status = 503, description = "Runtime unavailable"))
)]
pub async fn task_authorization_request(
    State(state): State<AppState>,
    proof: Option<Extension<AuthenticatedExecutionConfiguration>>,
    crate::auth::context::ScopedPath((namespace, tenant, agent, task_id)): crate::auth::context::ScopedPath<(String, String, String, uuid::Uuid)>,
    headers: HeaderMap,
    Json(request): Json<AgentAuthorizationOpen>,
) -> Response {
    let Some(Extension(proof)) = proof else {
        return error(StatusCode::FORBIDDEN, "private_authentication_required");
    };
    if headers
        .get("a2a-version")
        .is_some_and(|value| value != A2A_PROTOCOL_VERSION)
    {
        return error(StatusCode::BAD_REQUEST, "unsupported_a2a_version");
    }
    let Some(runtime) = &state.execution_authority else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "agent_services_unavailable",
        );
    };
    match runtime
        .open_agent_service_authorization(AgentServiceAuthorizationOpen {
            namespace: &namespace,
            tenant: &tenant,
            agent_id: &agent,
            task_id,
            authentication: &proof,
            authorization_request_id: &request.authorization_request_id,
        })
        .await
    {
        Ok(observed) => (
            StatusCode::OK,
            [
                ("a2a-version", A2A_PROTOCOL_VERSION.to_string()),
                ("cache-control", "no-store".to_string()),
                ("etag", super::a2a::task_cursor(observed.task_version, None)),
            ],
            Json(observed.task),
        )
            .into_response(),
        Err(cause) => service_error(cause),
    }
}

#[utoipa::path(
    post, path = "/a2a/agents/{agent}/v1/tasks/{id}/authorization:resolve", tag = "Governance",
    params(("agent" = String, Path),
        ("id" = String, Path), ("x-acteon-agent-source-context" = Option<String>, Header, description = "Original admission source context; mandatory for agent requesters")),
    request_body = AgentAuthorizationResolve,
    responses((status = 200, body = acteon_core::Task, description = "Task after verifier-backed authorization resolution"),
        (status = 400, description = "Invalid challenge binding"), (status = 403, description = "Original requester authentication required or verifier denied"),
        (status = 404, description = "Task unavailable to this requester"), (status = 409, description = "Challenge conflicts with task state"),
        (status = 503, description = "Verifier or runtime unavailable"))
)]
pub async fn task_authorization_resolve(
    State(state): State<AppState>,
    proof: Option<Extension<AuthenticatedExecutionConfiguration>>,
    crate::auth::context::ScopedPath((namespace, tenant, agent, task_id)): crate::auth::context::ScopedPath<(String, String, String, uuid::Uuid)>,
    headers: HeaderMap,
    Json(request): Json<AgentAuthorizationResolve>,
) -> Response {
    let Some(Extension(proof)) = proof else {
        return error(StatusCode::FORBIDDEN, "private_authentication_required");
    };
    if headers
        .get("a2a-version")
        .is_some_and(|value| value != A2A_PROTOCOL_VERSION)
    {
        return error(StatusCode::BAD_REQUEST, "unsupported_a2a_version");
    }
    let source = match parse_source_context(&headers) {
        Ok(source) => source,
        Err(code) => return error(StatusCode::BAD_REQUEST, code),
    };
    let Some(runtime) = &state.execution_authority else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "agent_services_unavailable",
        );
    };
    if let Some(expected) = headers.get(axum::http::header::IF_MATCH) {
        let Ok(expected) = expected.to_str() else {
            return error(StatusCode::BAD_REQUEST, "invalid_task_cursor");
        };
        let observed = runtime
            .observe_agent_service(AgentServiceObservation {
                namespace: &namespace,
                tenant: &tenant,
                agent_id: &agent,
                task_id,
                authentication: &proof,
                source_context: source.as_ref(),
            })
            .await;
        let observed = match observed {
            Ok(observed) => observed,
            Err(cause) => return service_error(cause),
        };
        if expected != super::a2a::task_cursor(observed.task_version, None) {
            return error(StatusCode::CONFLICT, "task_cursor_changed");
        }
    }
    match runtime
        .resolve_agent_service_authorization(AgentServiceAuthorizationResolve {
            observation: AgentServiceObservation {
                namespace: &namespace,
                tenant: &tenant,
                agent_id: &agent,
                task_id,
                authentication: &proof,
                source_context: source.as_ref(),
            },
            challenge_id: &request.challenge_id,
        })
        .await
    {
        Ok(observed) => (
            StatusCode::OK,
            [
                ("a2a-version", A2A_PROTOCOL_VERSION.to_string()),
                ("cache-control", "no-store".to_string()),
                ("etag", super::a2a::task_cursor(observed.task_version, None)),
            ],
            Json(observed.task),
        )
            .into_response(),
        Err(cause) => service_error(cause),
    }
}

/// Durable cancellation acknowledgement. `cancellation_confirmed` is true only
/// for a fenced local non-start or qualified provider no-effect finality.
#[derive(Serialize, utoipa::ToSchema)]
pub struct AgentServiceStopResponse {
    pub task: acteon_core::Task,
    pub future_starts_blocked: bool,
    pub cancellation_confirmed: bool,
    /// Provider-side outcome is distinct from the durable future-start fence.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_abort: Option<AgentServiceProviderAbort>,
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum AgentServiceProviderAbort {
    RestrictedOnly,
    Uncertain { attempt_id: String },
    Reconciled { proof_digest: String },
}

impl From<acteon_executor::governed::abort::ProviderAbortStatus> for AgentServiceProviderAbort {
    fn from(status: acteon_executor::governed::abort::ProviderAbortStatus) -> Self {
        use acteon_executor::governed::abort::ProviderAbortStatus;
        match status {
            ProviderAbortStatus::RestrictedOnly => Self::RestrictedOnly,
            ProviderAbortStatus::Uncertain { attempt_id } => Self::Uncertain { attempt_id },
            ProviderAbortStatus::Reconciled { proof_digest } => Self::Reconciled { proof_digest },
        }
    }
}

#[utoipa::path(
    post, path = "/a2a/agents/{agent}/v1/tasks/{id}/stop", tag = "Governance",
    params(("agent" = String, Path),
        ("id" = String, Path), ("x-acteon-agent-source-context" = Option<String>, Header, description = "Original admission source context; mandatory for agent requesters")),
    responses((status = 200, body = AgentServiceStopResponse),
        (status = 404, description = "Task unavailable to this requester"),
        (status = 503, description = "Restriction or observation acknowledgement unavailable; retry the same task"))
)]
pub async fn task_stop(
    State(state): State<AppState>,
    proof: Option<Extension<AuthenticatedExecutionConfiguration>>,
    crate::auth::context::ScopedPath((namespace, tenant, agent, task_id)): crate::auth::context::ScopedPath<(String, String, String, uuid::Uuid)>,
    headers: HeaderMap,
) -> Response {
    let Some(Extension(proof)) = proof else {
        return error(StatusCode::FORBIDDEN, "private_authentication_required");
    };
    if headers
        .get("a2a-version")
        .is_some_and(|v| v != A2A_PROTOCOL_VERSION)
    {
        return error(StatusCode::BAD_REQUEST, "unsupported_a2a_version");
    }
    let source = match parse_source_context(&headers) {
        Ok(source) => source,
        Err(code) => return error(StatusCode::BAD_REQUEST, code),
    };
    let Some(runtime) = &state.execution_authority else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "agent_services_unavailable",
        );
    };
    match Box::pin(runtime.stop_agent_service(AgentServiceObservation {
        namespace: &namespace,
        tenant: &tenant,
        agent_id: &agent,
        task_id,
        authentication: &proof,
        source_context: source.as_ref(),
    }))
    .await
    {
        Ok(receipt) => (
            StatusCode::OK,
            [
                ("a2a-version", A2A_PROTOCOL_VERSION),
                ("cache-control", "no-store"),
            ],
            Json(AgentServiceStopResponse {
                task: receipt.task,
                future_starts_blocked: receipt.future_starts_blocked,
                cancellation_confirmed: receipt.cancellation_confirmed,
                provider_abort: receipt.provider_abort.map(Into::into),
            }),
        )
            .into_response(),
        Err(cause) => service_error(cause),
    }
}
