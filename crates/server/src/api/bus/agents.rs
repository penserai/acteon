use super::*;

// =============================================================================
// Phase 4: Agent identity + shared inbox + heartbeat
// =============================================================================

/// Body of `POST /v1/bus/agents`.
#[derive(Debug, Deserialize, ToSchema)]
pub struct RegisterAgentRequest {
    pub agent_id: String,
    #[schema(ignore)]
    pub namespace: String,
    #[schema(ignore)]
    pub tenant: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// Override inbox topic (defaults to
    /// `{namespace}.{tenant}.agents-inbox`).
    #[serde(default)]
    pub inbox_topic: Option<String>,
    #[serde(default)]
    pub heartbeat_ttl_ms: Option<i64>,
    #[serde(default)]
    pub labels: HashMap<String, String>,
}

/// Body of `PUT /v1/bus/agents/{ns}/{t}/{id}`. Only the mutable fields
/// appear here — `agent_id`, `namespace`, `tenant`, `created_at`, and
/// `inbox_topic` are immutable after registration. (Migrating an
/// agent to a new inbox topic mid-flight would orphan in-flight
/// messages on the old topic; delete and re-register if you need a
/// different inbox.)
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateAgentRequest {
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub capabilities: Option<Vec<String>>,
    #[serde(default)]
    pub heartbeat_ttl_ms: Option<i64>,
    #[serde(default)]
    pub labels: Option<HashMap<String, String>>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AgentResponse {
    pub agent_id: String,
    pub namespace: String,
    pub tenant: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub capabilities: Vec<String>,
    pub inbox_topic: String,
    pub heartbeat_ttl_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_heartbeat_at: Option<DateTime<Utc>>,
    pub status: String,
    /// Operator lifecycle state — `"active"`, `"suspended"`,
    /// `"banned"`. Honors `admin_expires_at` (a Suspended row past
    /// its expiry reads as `"active"`).
    pub admin_state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub admin_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub admin_set_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub admin_set_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub admin_expires_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub labels: HashMap<String, String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ListAgentsResponse {
    pub agents: Vec<AgentResponse>,
    pub count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub examined: usize,
    pub index_migration: bool,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct ListAgentsParams {
    #[serde(default)]
    #[param(ignore)]
    pub namespace: Option<String>,
    #[serde(default)]
    #[param(ignore)]
    pub tenant: Option<String>,
    /// Filter to agents advertising this capability token.
    #[serde(default)]
    pub capability: Option<String>,
    /// Filter by derived status (`online`, `idle`, `dead`, `unknown`).
    #[serde(default)]
    pub status: Option<String>,
    /// Filter by operator admin state (`active`, `suspended`,
    /// `banned`). Compared against the *effective* state — a
    /// Suspended row past its expiry filters as `active`.
    #[serde(default)]
    pub admin_state: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub cursor: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct HeartbeatResponse {
    pub agent_id: String,
    pub last_heartbeat_at: DateTime<Utc>,
    pub status: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SendToAgentRequest {
    /// Free-form payload.
    #[schema(value_type = Object)]
    pub payload: serde_json::Value,
    /// Optional operator-set headers. `acteon.*` keys are reserved.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SendToAgentResponse {
    pub inbox_topic: String,
    pub agent_id: String,
    pub partition: i32,
    pub offset: i64,
    pub produced_at: DateTime<Utc>,
}

#[cfg(feature = "bus")]
pub(super) fn agent_to_response(a: &acteon_core::Agent) -> AgentResponse {
    AgentResponse {
        agent_id: a.agent_id.clone(),
        namespace: a.namespace.clone(),
        tenant: a.tenant.clone(),
        display_name: a.display_name.clone(),
        capabilities: a.capabilities.clone(),
        inbox_topic: a.effective_inbox_topic(),
        heartbeat_ttl_ms: a.heartbeat_ttl_ms,
        last_heartbeat_at: a.last_heartbeat_at,
        status: agent_status_str(a.status()),
        // Surface the *effective* admin state so a stale Suspended
        // row past its expiry shows up as active without waiting
        // for a write to happen.
        admin_state: a.effective_admin_state().as_str().to_string(),
        admin_reason: a.admin_reason.clone(),
        admin_set_by: a.admin_set_by.clone(),
        admin_set_at: a.admin_set_at,
        admin_expires_at: a.admin_expires_at,
        labels: a.labels.clone(),
        created_at: a.created_at,
        updated_at: a.updated_at,
    }
}

#[cfg(feature = "bus")]
fn agent_status_str(s: acteon_core::AgentStatus) -> String {
    match s {
        acteon_core::AgentStatus::Online => "online",
        acteon_core::AgentStatus::Idle => "idle",
        acteon_core::AgentStatus::Dead => "dead",
        acteon_core::AgentStatus::Unknown => "unknown",
    }
    .to_string()
}

/// Ensure the shared inbox topic exists in state + Kafka. Called from
/// `register_agent` and `send_to_agent` — first agent to register a
/// `(namespace, tenant)` causes the topic to be auto-created; every
/// subsequent call is a no-op (state lookup short-circuits).
///
/// Returns `Ok(topic_name)` on success. We deliberately `set(&key)`
/// the row unconditionally after creation: a crash between Kafka
/// create and state insert would otherwise leave the inbox topic in
/// Kafka but unregistered in Acteon, which would fail the publish-
/// edge governance check.
#[cfg(feature = "bus")]
async fn ensure_agent_inbox_topic(
    state: &AppState,
    namespace: &str,
    tenant: &str,
    inbox_topic_name: &str,
) -> Result<(), axum::response::Response> {
    // Defense in depth: every caller-facing handler validates
    // `parse_kafka_name` upstream, but if a future caller forgot,
    // the previous `splitn(3,'.').nth(2).unwrap_or(_)` fallback would
    // silently provision a topic under `{ns}.{tenant}.{full-bad-name}`
    // while the producer side used the bad name unchanged — split
    // brain. Reject unparseable names here too so the contract is
    // enforced at the boundary.
    let (parsed_ns, parsed_tenant, leaf_name) =
        parse_kafka_name(inbox_topic_name).map_err(|msg| {
            (
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse {
                    error: format!("invalid inbox topic name '{inbox_topic_name}': {msg}"),
                }),
            )
                .into_response()
        })?;
    if parsed_ns != namespace || parsed_tenant != tenant {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                error: format!(
                    "inbox topic '{inbox_topic_name}' crosses tenants: must be under {namespace}.{tenant}"
                ),
            }),
        )
            .into_response());
    }
    let key = StateKey::new(
        namespace.to_string(),
        tenant.to_string(),
        KeyKind::BusTopic,
        inbox_topic_name,
    );
    let Some(backend) = state.bus_backend.as_ref() else {
        return Err(service_unavailable("bus feature not enabled"));
    };
    let store: std::sync::Arc<dyn acteon_state::StateStore> = {
        let gw = state.gateway.as_ref();
        gw.state_store().clone()
    };
    if matches!(store.get(&key).await, Ok(Some(_))) {
        return Ok(());
    }
    let topic = Topic::new(leaf_name, namespace, tenant);
    if let Err(e) = topic.validate() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                error: format!("invalid inbox topic name '{inbox_topic_name}': {e}"),
            }),
        )
            .into_response());
    }
    let body = match serde_json::to_string(&topic) {
        Ok(b) => b,
        Err(e) => {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: e.to_string(),
                }),
            )
                .into_response());
        }
    };
    if let Err(e) = store.set(&key, &body, None).await {
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: e.to_string(),
            }),
        )
            .into_response());
    }
    if let Err(e) = backend.create_topic(&topic).await {
        // The shared inbox is a tenant-scoped, agent-shared resource.
        // `TopicAlreadyExists` here means another concurrent
        // registration already provisioned it (or it pre-existed in
        // Kafka). Both cases are benign for the agent we're
        // registering — the inbox row in state is still our canonical
        // record, and `send_to_agent` will work either way. Anything
        // else is a real backend failure but we don't fail the
        // registration; the state row remains and operators can
        // reconcile. `&e` keeps the value live for the trace below.
        if !matches!(&e, acteon_bus::BusError::TopicAlreadyExists(_)) {
            tracing::warn!(
                error = %e,
                topic = %inbox_topic_name,
                "auto-create of agent inbox topic returned a non-AlreadyExists error; continuing with state row as canonical",
            );
        }
    }
    Ok(())
}

#[utoipa::path(
    post,
    path = "/v1/bus/agents",
    tag = "bus",
    request_body = RegisterAgentRequest,
    responses(
        (status = 201, description = "Agent registered", body = AgentResponse),
        (status = 400, description = "Invalid agent definition", body = ErrorResponse),
        (status = 409, description = "Agent already exists", body = ErrorResponse),
        (status = 503, description = "Bus feature disabled", body = ErrorResponse),
    ),
)]
#[allow(clippy::too_many_lines)]
pub async fn register_agent(
    State(state): State<AppState>,
    #[cfg(feature = "bus")] axum::Extension(identity): axum::Extension<CallerIdentity>,
    ScopedJson(req): ScopedJson<RegisterAgentRequest>,
) -> impl IntoResponse {
    #[cfg(feature = "bus")]
    {
        if state.bus_backend.is_none() {
            return service_unavailable("bus feature not enabled");
        }
        if let Err(resp) =
            authorize_bus_op(&identity, &req.tenant, &req.namespace, BusOp::ManageAgent)
        {
            return resp;
        }
        if let Some(response) =
            super::registry_guard::refuse_unjournaled_write(&state, &req.namespace, &req.tenant)
                .await
        {
            return response;
        }
        let mut agent = acteon_core::Agent::new(&req.agent_id, &req.namespace, &req.tenant);
        agent.display_name = req.display_name.clone();
        agent.capabilities = req.capabilities.clone();
        agent.inbox_topic = req.inbox_topic.clone();
        if let Some(ttl) = req.heartbeat_ttl_ms {
            agent.heartbeat_ttl_ms = ttl;
        }
        if let Err(resp) = validate_user_labels(&req.labels) {
            return resp;
        }
        agent.labels = req.labels.clone();
        if let Err(e) = agent.validate() {
            return (
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse {
                    error: e.to_string(),
                }),
            )
                .into_response();
        }
        let inbox = agent.effective_inbox_topic();
        // Require that a custom inbox belongs to the same tenant. Same
        // check we enforce on subscriptions so an agent can't hijack
        // another tenant's topic. Fail-closed: an unparseable
        // override is rejected — the previous `if let Ok && ...` form
        // silently accepted malformed names that bypassed the tenant
        // check entirely (Phase 5 review found the same shape there).
        if let Some(override_topic) = req.inbox_topic.as_deref() {
            match parse_kafka_name(override_topic) {
                Ok((topic_ns, topic_t, _)) => {
                    if topic_ns != agent.namespace || topic_t != agent.tenant {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(ErrorResponse {
                                error: format!(
                                    "inbox topic {override_topic} crosses tenants: must be under {}.{}",
                                    agent.namespace, agent.tenant
                                ),
                            }),
                        )
                            .into_response();
                    }
                }
                Err(msg) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(ErrorResponse {
                            error: format!("inbox topic '{override_topic}' is invalid: {msg}"),
                        }),
                    )
                        .into_response();
                }
            }
        }
        let key = StateKey::new(
            agent.namespace.clone(),
            agent.tenant.clone(),
            KeyKind::BusAgent,
            agent.id(),
        );
        // Provision the shared inbox topic before reserving the agent
        // id. Inbox provisioning is idempotent across concurrent
        // registrations (any `TopicAlreadyExists` is benign — see
        // `ensure_agent_inbox_topic`); the atomic agent reservation
        // below is what guarantees only one caller wins for a given
        // `agent_id`.
        if let Err(resp) =
            ensure_agent_inbox_topic(&state, &agent.namespace, &agent.tenant, &inbox).await
        {
            return resp;
        }
        let payload = match serde_json::to_string(&agent) {
            Ok(s) => s,
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ErrorResponse {
                        error: e.to_string(),
                    }),
                )
                    .into_response();
            }
        };
        let gw = state.gateway.as_ref();
        match gw.state_store().check_and_set(&key, &payload, None).await {
            Ok(true) => {}
            Ok(false) => {
                return (
                    StatusCode::CONFLICT,
                    Json(ErrorResponse {
                        error: format!(
                            "agent {}.{}.{} already registered",
                            agent.namespace, agent.tenant, agent.agent_id
                        ),
                    }),
                )
                    .into_response();
            }
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ErrorResponse {
                        error: e.to_string(),
                    }),
                )
                    .into_response();
            }
        }
        (StatusCode::CREATED, Json(agent_to_response(&agent))).into_response()
    }
    #[cfg(not(feature = "bus"))]
    {
        let _ = (state, req);
        service_unavailable("bus feature not compiled")
    }
}

#[utoipa::path(
    get,
    path = "/v1/bus/agents",
    tag = "bus",
    params(ListAgentsParams),
    responses(
        (status = 200, description = "Agent list", body = ListAgentsResponse),
        (status = 503, description = "Bus feature disabled", body = ErrorResponse),
    ),
)]
pub async fn list_agents(
    State(state): State<AppState>,
    #[cfg(feature = "bus")] axum::Extension(identity): axum::Extension<CallerIdentity>,
    ScopedQuery(params): ScopedQuery<ListAgentsParams>,
) -> impl IntoResponse {
    #[cfg(feature = "bus")]
    {
        if state.bus_backend.is_none() {
            return service_unavailable("bus feature not enabled");
        }
        let gw = state.gateway.as_ref();
        let limit = params.limit.unwrap_or(100);
        if !(1..=100).contains(&limit) {
            return (
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse {
                    error: "limit must be between 1 and 100".into(),
                }),
            )
                .into_response();
        }
        let page = match bus_bounded_page(
            gw.state_store().as_ref(),
            params.namespace.as_deref(),
            params.tenant.as_deref(),
            KeyKind::BusAgent,
            None,
            params.cursor.as_deref(),
            limit,
        )
        .await
        {
            Ok(p) => p,
            Err(e) => {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(ErrorResponse {
                        error: e.to_string(),
                    }),
                )
                    .into_response();
            }
        };
        let agents: Vec<acteon_core::Agent> = page
            .entries
            .into_iter()
            .filter_map(|(_, v)| serde_json::from_str::<acteon_core::Agent>(&v).ok())
            .filter(|a| params.namespace.as_deref().is_none_or(|n| a.namespace == n))
            .filter(|a| params.tenant.as_deref().is_none_or(|t| a.tenant == t))
            .filter(|a| {
                params
                    .capability
                    .as_deref()
                    .is_none_or(|c| a.capabilities.iter().any(|cap| cap == c))
            })
            .filter(|a| identity.is_authorized(&a.tenant, &a.namespace, "bus", "agent"))
            .filter(|a| {
                params
                    .status
                    .as_deref()
                    .is_none_or(|s| agent_status_str(a.status()).eq_ignore_ascii_case(s))
            })
            .filter(|a| {
                params
                    .admin_state
                    .as_deref()
                    // Compare against the *effective* state so a
                    // Suspended row past its expiry filters as
                    // `active` — matches what `agent_to_response`
                    // returns.
                    .is_none_or(|s| a.effective_admin_state().as_str().eq_ignore_ascii_case(s))
            })
            .collect();
        let responses: Vec<AgentResponse> = agents.iter().map(agent_to_response).collect();
        let count = responses.len();
        (
            StatusCode::OK,
            Json(ListAgentsResponse {
                agents: responses,
                count,
                next_cursor: page.next_cursor,
                examined: page.examined,
                index_migration: page.index_migration,
            }),
        )
            .into_response()
    }
    #[cfg(not(feature = "bus"))]
    {
        let _ = (state, params);
        service_unavailable("bus feature not compiled")
    }
}

#[utoipa::path(
    get,
    path = "/v1/bus/agents/{agent_id}",
    tag = "bus",
    params(
        ("agent_id" = String, Path),
    ),
    responses(
        (status = 200, description = "Agent detail", body = AgentResponse),
        (status = 404, description = "Agent not found", body = ErrorResponse),
        (status = 503, description = "Bus feature disabled", body = ErrorResponse),
    ),
)]
pub async fn get_agent(
    State(state): State<AppState>,
    #[cfg(feature = "bus")] axum::Extension(identity): axum::Extension<CallerIdentity>,
    crate::auth::context::ScopedPath((namespace, tenant, agent_id)): crate::auth::context::ScopedPath<(String, String, String)>,
) -> impl IntoResponse {
    #[cfg(feature = "bus")]
    {
        if state.bus_backend.is_none() {
            return service_unavailable("bus feature not enabled");
        }
        if let Err(resp) = authorize_bus_op(&identity, &tenant, &namespace, BusOp::AgentRead) {
            return resp;
        }
        match load_agent(&state, &namespace, &tenant, &agent_id).await {
            Ok(a) => (StatusCode::OK, Json(agent_to_response(&a))).into_response(),
            Err(resp) => resp,
        }
    }
    #[cfg(not(feature = "bus"))]
    {
        let _ = (state, namespace, tenant, agent_id);
        service_unavailable("bus feature not compiled")
    }
}

#[utoipa::path(
    put,
    path = "/v1/bus/agents/{agent_id}",
    tag = "bus",
    request_body = UpdateAgentRequest,
    params(
        ("agent_id" = String, Path),
    ),
    responses(
        (status = 200, description = "Agent updated", body = AgentResponse),
        (status = 400, description = "Invalid update", body = ErrorResponse),
        (status = 404, description = "Agent not found", body = ErrorResponse),
        (status = 503, description = "Bus feature disabled", body = ErrorResponse),
    ),
)]
pub async fn update_agent(
    State(state): State<AppState>,
    #[cfg(feature = "bus")] axum::Extension(identity): axum::Extension<CallerIdentity>,
    crate::auth::context::ScopedPath((namespace, tenant, agent_id)): crate::auth::context::ScopedPath<(String, String, String)>,
    Json(req): Json<UpdateAgentRequest>,
) -> impl IntoResponse {
    #[cfg(feature = "bus")]
    {
        if state.bus_backend.is_none() {
            return service_unavailable("bus feature not enabled");
        }
        if let Err(resp) = authorize_bus_op(&identity, &tenant, &namespace, BusOp::ManageAgent) {
            return resp;
        }
        if let Some(response) =
            super::registry_guard::refuse_unjournaled_write(&state, &namespace, &tenant).await
        {
            return response;
        }
        let key = StateKey::new(
            namespace.clone(),
            tenant.clone(),
            KeyKind::BusAgent,
            &agent_id,
        );
        let missing = format!("agent {namespace}.{tenant}.{agent_id} not found");
        if let Some(labels) = &req.labels
            && let Err(resp) = validate_user_labels(labels)
        {
            return resp;
        }
        let req_display = req.display_name.clone();
        let req_caps = req.capabilities.clone();
        let req_ttl = req.heartbeat_ttl_ms;
        let req_labels = req.labels.clone();
        let result = cas_update::<acteon_core::Agent, _>(&state, &key, &missing, |agent| {
            if let Some(d) = req_display.clone() {
                agent.display_name = Some(d);
            }
            if let Some(c) = req_caps.clone() {
                agent.capabilities = c;
            }
            if let Some(ttl) = req_ttl {
                agent.heartbeat_ttl_ms = ttl;
            }
            if let Some(l) = req_labels.clone() {
                agent.labels = l;
            }
            agent.updated_at = Utc::now();
            agent.validate().map_err(|e| {
                (
                    StatusCode::BAD_REQUEST,
                    Json(ErrorResponse {
                        error: e.to_string(),
                    }),
                )
                    .into_response()
            })
        })
        .await;
        match result {
            Ok(agent) => (StatusCode::OK, Json(agent_to_response(&agent))).into_response(),
            Err(resp) => resp,
        }
    }
    #[cfg(not(feature = "bus"))]
    {
        let _ = (state, namespace, tenant, agent_id, req);
        service_unavailable("bus feature not compiled")
    }
}

#[utoipa::path(
    delete,
    path = "/v1/bus/agents/{agent_id}",
    tag = "bus",
    params(
        ("agent_id" = String, Path),
    ),
    responses(
        (status = 204, description = "Agent deleted"),
        (status = 404, description = "Agent not found", body = ErrorResponse),
        (status = 503, description = "Bus feature disabled", body = ErrorResponse),
    ),
)]
pub async fn delete_agent(
    State(state): State<AppState>,
    #[cfg(feature = "bus")] axum::Extension(identity): axum::Extension<CallerIdentity>,
    crate::auth::context::ScopedPath((namespace, tenant, agent_id)): crate::auth::context::ScopedPath<(String, String, String)>,
) -> impl IntoResponse {
    #[cfg(feature = "bus")]
    {
        if state.bus_backend.is_none() {
            return service_unavailable("bus feature not enabled");
        }
        if let Err(resp) = authorize_bus_op(&identity, &tenant, &namespace, BusOp::ManageAgent) {
            return resp;
        }
        if let Some(response) =
            super::registry_guard::refuse_unjournaled_write(&state, &namespace, &tenant).await
        {
            return response;
        }
        let key = StateKey::new(
            namespace.clone(),
            tenant.clone(),
            KeyKind::BusAgent,
            &agent_id,
        );
        let gw = state.gateway.as_ref();
        match gw.state_store().get(&key).await {
            Ok(Some(_)) => {}
            Ok(None) => {
                return (
                    StatusCode::NOT_FOUND,
                    Json(ErrorResponse {
                        error: format!("agent {namespace}.{tenant}.{agent_id} not found"),
                    }),
                )
                    .into_response();
            }
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ErrorResponse {
                        error: e.to_string(),
                    }),
                )
                    .into_response();
            }
        }
        if let Err(e) = gw.state_store().delete(&key).await {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: e.to_string(),
                }),
            )
                .into_response();
        }
        StatusCode::NO_CONTENT.into_response()
    }
    #[cfg(not(feature = "bus"))]
    {
        let _ = (state, namespace, tenant, agent_id);
        service_unavailable("bus feature not compiled")
    }
}

#[utoipa::path(
    post,
    path = "/v1/bus/agents/{agent_id}/heartbeat",
    tag = "bus",
    params(
        ("agent_id" = String, Path),
    ),
    responses(
        (status = 200, description = "Heartbeat recorded", body = HeartbeatResponse),
        (status = 404, description = "Agent not found", body = ErrorResponse),
        (status = 503, description = "Bus feature disabled", body = ErrorResponse),
    ),
)]
pub async fn heartbeat_agent(
    State(state): State<AppState>,
    #[cfg(feature = "bus")] axum::Extension(identity): axum::Extension<CallerIdentity>,
    crate::auth::context::ScopedPath((namespace, tenant, agent_id)): crate::auth::context::ScopedPath<(String, String, String)>,
) -> impl IntoResponse {
    #[cfg(feature = "bus")]
    {
        if state.bus_backend.is_none() {
            return service_unavailable("bus feature not enabled");
        }
        if let Err(resp) = authorize_bus_op(&identity, &tenant, &namespace, BusOp::AgentAccess) {
            return resp;
        }
        // An executor may report only its authenticated, grant-bound identity.
        if identity.role == crate::auth::role::Role::Executor
            && identity
                .bus_agent_id_for_scope(&tenant, &namespace)
                .ok()
                .flatten()
                != Some(agent_id.as_str())
        {
            return (
                StatusCode::FORBIDDEN,
                Json(ErrorResponse {
                    error: "executor heartbeat requires its own grant-bound agent identity".into(),
                }),
            )
                .into_response();
        }
        let key = StateKey::new(
            namespace.clone(),
            tenant.clone(),
            KeyKind::BusAgent,
            &agent_id,
        );
        let missing = format!("agent {namespace}.{tenant}.{agent_id} not found");
        let result = cas_update::<acteon_core::Agent, _>(&state, &key, &missing, |agent| {
            let now = Utc::now();
            agent.last_heartbeat_at = Some(now);
            agent.updated_at = now;
            Ok(())
        })
        .await;
        match result {
            Ok(agent) => {
                let now = agent.last_heartbeat_at.unwrap_or_else(Utc::now);
                (
                    StatusCode::OK,
                    Json(HeartbeatResponse {
                        agent_id: agent.agent_id.clone(),
                        last_heartbeat_at: now,
                        status: agent_status_str(agent.status_at(now)),
                    }),
                )
                    .into_response()
            }
            Err(resp) => resp,
        }
    }
    #[cfg(not(feature = "bus"))]
    {
        let _ = (state, namespace, tenant, agent_id);
        service_unavailable("bus feature not compiled")
    }
}

#[utoipa::path(
    post,
    path = "/v1/bus/agents/{agent_id}/send",
    tag = "bus",
    request_body = SendToAgentRequest,
    params(
        ("agent_id" = String, Path),
    ),
    responses(
        (status = 200, description = "Message delivered to inbox", body = SendToAgentResponse),
        (status = 400, description = "Reserved header or invalid payload", body = ErrorResponse),
        (status = 404, description = "Agent not found", body = ErrorResponse),
        (status = 503, description = "Bus feature disabled", body = ErrorResponse),
    ),
)]
// One handler covers: auth gate, header validation, agent lookup,
// admin-state check, inbox-topic existence probe, message build +
// produce, and the bus-feature-off fallback. Splitting would force
// threading the bus backend handle and the error response type
// through several helpers for purely cosmetic benefit.
#[allow(clippy::too_many_lines)]
pub async fn send_to_agent(
    State(state): State<AppState>,
    #[cfg(feature = "bus")] axum::Extension(identity): axum::Extension<CallerIdentity>,
    crate::auth::context::ScopedPath((namespace, tenant, agent_id)): crate::auth::context::ScopedPath<(String, String, String)>,
    Json(req): Json<SendToAgentRequest>,
) -> impl IntoResponse {
    #[cfg(feature = "bus")]
    {
        let Some(backend) = state.bus_backend.as_ref() else {
            return service_unavailable("bus feature not enabled");
        };
        // Two-level auth: caller must hold AgentAccess (so random
        // publishers can't target arbitrary agents) and Publish on the
        // inbox topic's tenant (reusing the same gate as direct
        // `/v1/bus/publish`).
        if let Err(resp) = authorize_bus_op(&identity, &tenant, &namespace, BusOp::AgentAccess) {
            return resp;
        }
        if let Err(resp) = authorize_bus_op(&identity, &tenant, &namespace, BusOp::Publish) {
            return resp;
        }
        if let Err(resp) = validate_user_headers(&req.headers) {
            return resp;
        }
        if let Some(reserved) = req.headers.keys().find(|k| k.starts_with("acteon.")) {
            return (
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse {
                    error: format!(
                        "header '{reserved}' uses the reserved 'acteon.' prefix; those are set by the server"
                    ),
                }),
            )
                .into_response();
        }
        let agent = match load_agent(&state, &namespace, &tenant, &agent_id).await {
            Ok(a) => a,
            Err(resp) => return resp,
        };
        // Admin-state enforcement: a Suspended / Banned agent is not
        // routable. Returns 403 with the operator-supplied reason
        // (when present) so the caller knows *why* — but never the
        // operator's identity (`admin_set_by` is omitted).
        let effective = agent.effective_admin_state();
        if !effective.is_routable() {
            let reason_part = agent
                .admin_reason
                .as_deref()
                .map(|r| format!(": {r}"))
                .unwrap_or_default();
            return (
                StatusCode::FORBIDDEN,
                Json(ErrorResponse {
                    error: format!(
                        "agent {namespace}/{tenant}/{agent_id} is {}{reason_part}",
                        effective.as_str(),
                    ),
                }),
            )
                .into_response();
        }
        let inbox = agent.effective_inbox_topic();
        // Defensive: confirm the inbox topic is still registered. In
        // normal flow `register_agent` guarantees this, but operators
        // can delete the topic out from under the agent and we want a
        // clean 404 rather than a downstream Kafka error.
        let inbox_key = StateKey::new(namespace.clone(), tenant.clone(), KeyKind::BusTopic, &inbox);
        {
            let gw = state.gateway.as_ref();
            match gw.state_store().get(&inbox_key).await {
                Ok(Some(_)) => {}
                Ok(None) => {
                    return (
                        StatusCode::NOT_FOUND,
                        Json(ErrorResponse {
                            error: format!(
                                "agent inbox topic {inbox} is not registered; re-register the agent or create the topic"
                            ),
                        }),
                    )
                        .into_response();
                }
                Err(e) => {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(ErrorResponse {
                            error: e.to_string(),
                        }),
                    )
                        .into_response();
                }
            }
        }
        // Key by agent_id so Kafka's partitioner routes all messages
        // for a given agent to a stable partition — gives us per-agent
        // FIFO without any extra subscription machinery.
        let mut msg = acteon_bus::BusMessage::new(inbox.clone(), req.payload.clone())
            .with_key(&agent.agent_id);
        for (k, v) in &req.headers {
            msg = msg.with_header(k.clone(), v.clone());
        }
        // Stamp the recipient so subscribers can route locally without
        // parsing the payload. `with_header` silently drops reserved
        // `acteon.*` keys — the server inserts them directly.
        msg.headers
            .insert("acteon.agent.id".into(), agent.agent_id.clone());
        match backend.produce(msg).await {
            Ok(receipt) => (
                StatusCode::OK,
                Json(SendToAgentResponse {
                    inbox_topic: receipt.topic,
                    agent_id: agent.agent_id,
                    partition: receipt.partition,
                    offset: receipt.offset,
                    produced_at: receipt.timestamp,
                }),
            )
                .into_response(),
            Err(e) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: e.to_string(),
                }),
            )
                .into_response(),
        }
    }
    #[cfg(not(feature = "bus"))]
    {
        let _ = (state, namespace, tenant, agent_id, req);
        service_unavailable("bus feature not compiled")
    }
}

// =========================================================================
// Agent admin lifecycle — Active / Suspended / Banned
//
// One mutation endpoint at `/admin-state` (rather than three separate
// `/ban`, `/suspend`, `/reinstate` endpoints): keeps the route surface
// minimal, makes "change state" one auditable event, and lets a future
// fourth state (e.g. `ReadOnly`) land without inventing a new URL.
// =========================================================================

/// Request body for `PUT /v1/bus/agents/{ns}/{tenant}/{id}/admin-state`.
#[derive(Debug, Deserialize, ToSchema)]
pub struct SetAgentAdminStateRequest {
    /// Target admin state. One of `"active"`, `"suspended"`,
    /// `"banned"`.
    pub admin_state: acteon_core::AgentAdminState,
    /// Operator-supplied free-text reason. Surfaced to a caller of
    /// `send_to_agent` on the `403 Forbidden` returned by a blocked
    /// agent — keep it terse, no secrets.
    #[serde(default)]
    pub reason: Option<String>,
    /// Optional expiry. Honored only for `Suspended`; silently
    /// dropped for `Active` / `Banned`. A `Suspended` row past this
    /// point reads as `Active` (auto-reinstate).
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
}

#[utoipa::path(
    put,
    path = "/v1/bus/agents/{agent_id}/admin-state",
    tag = "bus",
    request_body = SetAgentAdminStateRequest,
    responses(
        (status = 200, description = "Admin state set", body = AgentResponse),
        (status = 400, description = "Validation failure", body = ErrorResponse),
        (status = 403, description = "Caller lacks ManageAgent permission", body = ErrorResponse),
        (status = 404, description = "Agent not found", body = ErrorResponse),
        (status = 409, description = "CAS contention exhausted", body = ErrorResponse),
        (status = 503, description = "Bus feature disabled", body = ErrorResponse),
    ),
)]
pub async fn set_agent_admin_state(
    State(state): State<AppState>,
    #[cfg(feature = "bus")] axum::Extension(identity): axum::Extension<CallerIdentity>,
    crate::auth::context::ScopedPath((namespace, tenant, agent_id)): crate::auth::context::ScopedPath<(String, String, String)>,
    Json(req): Json<SetAgentAdminStateRequest>,
) -> impl IntoResponse {
    #[cfg(feature = "bus")]
    {
        if state.bus_backend.is_none() {
            return service_unavailable("bus feature not enabled");
        }
        // Only operators with `ManageAgent` may flip admin state —
        // it's a moderation surface, not an end-user one.
        if let Err(resp) = authorize_bus_op(&identity, &tenant, &namespace, BusOp::ManageAgent) {
            return resp;
        }
        if let Some(response) =
            super::registry_guard::refuse_unjournaled_write(&state, &namespace, &tenant).await
        {
            return response;
        }
        // Reason length: keep DLQ-style cap so a 1MB reason can't
        // be smuggled into the agent row.
        if let Some(r) = req.reason.as_deref()
            && r.len() > 4_096
        {
            return (
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse {
                    error: "reason exceeds 4096 bytes".to_string(),
                }),
            )
                .into_response();
        }
        // Reject an expiry on Active / Banned — Active doesn't need
        // one, Banned silently drops it but a 400 here makes the
        // contract explicit to the caller.
        if req.expires_at.is_some()
            && !matches!(req.admin_state, acteon_core::AgentAdminState::Suspended)
        {
            return (
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse {
                    error: "expires_at is only valid for admin_state=suspended".to_string(),
                }),
            )
                .into_response();
        }
        let key = StateKey::new(
            namespace.clone(),
            tenant.clone(),
            KeyKind::BusAgent,
            agent_id.clone(),
        );
        let set_by = Some(identity.id.clone());
        let reason = req.reason.clone();
        let expires_at = req.expires_at;
        let target = req.admin_state;
        let updated = match cas_update::<acteon_core::Agent, _>(
            &state,
            &key,
            &format!("agent {namespace}.{tenant}.{agent_id} not found"),
            move |agent| {
                agent.apply_admin_state(target, reason.clone(), set_by.clone(), expires_at);
                Ok(())
            },
        )
        .await
        {
            Ok(a) => a,
            Err(resp) => return resp,
        };
        (StatusCode::OK, Json(agent_to_response(&updated))).into_response()
    }
    #[cfg(not(feature = "bus"))]
    {
        let _ = (state, namespace, tenant, agent_id, req);
        service_unavailable("bus feature not compiled")
    }
}

/// Direct `StateKey` lookup of an agent record.
#[cfg(feature = "bus")]
async fn load_agent(
    state: &AppState,
    namespace: &str,
    tenant: &str,
    agent_id: &str,
) -> Result<acteon_core::Agent, axum::response::Response> {
    let key = StateKey::new(
        namespace.to_string(),
        tenant.to_string(),
        KeyKind::BusAgent,
        agent_id.to_string(),
    );
    let gw = state.gateway.as_ref();
    match gw.state_store().get(&key).await {
        Ok(Some(raw)) => serde_json::from_str::<acteon_core::Agent>(&raw).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: format!("corrupt agent record for {namespace}.{tenant}.{agent_id}: {e}"),
                }),
            )
                .into_response()
        }),
        Ok(None) => Err((
            StatusCode::NOT_FOUND,
            Json(ErrorResponse {
                error: format!("agent {namespace}.{tenant}.{agent_id} not found"),
            }),
        )
            .into_response()),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: e.to_string(),
            }),
        )
            .into_response()),
    }
}
