use super::*;

// =============================================================================
// Phase 5: Conversations — multi-agent threads on a shared events topic
// =============================================================================

/// Body of `POST /v1/bus/conversations`.
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateConversationRequest {
    pub conversation_id: String,
    #[schema(ignore)]
    pub namespace: String,
    #[schema(ignore)]
    pub tenant: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub participants: Vec<String>,
    /// Override the events topic this conversation produces to.
    /// Defaults to `{ns}.{tenant}.conversations-events`.
    #[serde(default)]
    pub events_topic: Option<String>,
    #[serde(default)]
    pub labels: HashMap<String, String>,
}

/// Body of `PUT /v1/bus/conversations/{ns}/{t}/{id}`. Mutable fields
/// only. `id`, `namespace`, `tenant`, `created_at`, `events_topic`,
/// and `state` are immutable from this endpoint — state changes go
/// through `/transition`, and the events topic is set once at
/// registration time. Mid-flight events-topic swaps would orphan
/// in-flight messages on the old topic and have been a topic-
/// injection vector when the validation was incomplete; closed by
/// removing the field.
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateConversationRequest {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub participants: Option<Vec<String>>,
    #[serde(default)]
    pub labels: Option<HashMap<String, String>>,
}

/// Body of `POST /v1/bus/conversations/{ns}/{t}/{id}/transition`.
#[derive(Debug, Deserialize, ToSchema)]
pub struct ConversationTransitionRequest {
    pub transition: acteon_core::ConversationTransition,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ConversationResponse {
    pub conversation_id: String,
    pub namespace: String,
    pub tenant: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub state: acteon_core::ConversationState,
    pub participants: Vec<String>,
    pub events_topic: String,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub labels: HashMap<String, String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ListConversationsResponse {
    pub conversations: Vec<ConversationResponse>,
    pub count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub examined: usize,
    pub index_migration: bool,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct ListConversationsParams {
    #[serde(default)]
    #[param(ignore)]
    pub namespace: Option<String>,
    #[serde(default)]
    #[param(ignore)]
    pub tenant: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    /// Filter conversations whose participant list contains this `agent_id`.
    #[serde(default)]
    pub participant: Option<String>,
    /// Candidate page budget (1..=100; default 100).
    #[serde(default)]
    pub limit: Option<usize>,
    /// Opaque continuation cursor from the previous page.
    #[serde(default)]
    pub cursor: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct AppendConversationMessageRequest {
    /// Free-form payload — the same shape as `/v1/bus/publish`.
    #[schema(value_type = Object)]
    pub payload: serde_json::Value,
    /// Optional sender (an `agent_id`). Stamped as
    /// `acteon.conversation.sender` header so subscribers can route
    /// locally without parsing the payload. Server-validated against
    /// the conversation's participant list when one is configured.
    #[serde(default)]
    pub sender: Option<String>,
    /// Operator-supplied headers; `acteon.*` prefix is reserved.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AppendConversationMessageResponse {
    pub events_topic: String,
    pub conversation_id: String,
    pub partition: i32,
    pub offset: i64,
    pub produced_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct ReplayConversationParams {
    /// `earliest` (default — full thread) or `latest` (only new
    /// messages, useful as a probe). Ignored when `cursor` is set.
    #[serde(default)]
    pub from: Option<String>,
    /// Hard cap on returned messages. Default 200, max 1000.
    #[serde(default)]
    pub limit: Option<usize>,
    /// How long to wait for messages before returning a partial result.
    /// Default 1500ms; bounds replay latency on quiet topics.
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// Resume token from a previous response's `cursor`. When set,
    /// `from` is ignored and the scan picks up at the per-partition
    /// offsets the previous call left off at.
    #[serde(default)]
    pub cursor: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ReplayMessageEntry {
    pub partition: i32,
    pub offset: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[schema(value_type = Object)]
    pub payload: serde_json::Value,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    pub timestamp: DateTime<Utc>,
}

/// Why the replay loop terminated. Distinguishes end-of-stream
/// (operator caller is done) from a partial result (operator must
/// paginate via `cursor`). The previous `limit_reached: bool` shape
/// silently lied on timeout: a timeout-bounded scan that didn't hit
/// the count limit reported `false`, suggesting the thread was
/// drained when in fact the server just gave up early. Now every
/// non-`Complete` reason carries an explicit cursor.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReplayExitReason {
    /// The scan reached or surpassed every partition's high-water
    /// mark **as snapshotted at the moment the request started**.
    /// The caller has every message that existed when they asked.
    ///
    /// **Snapshot semantics**: new messages produced *after* the
    /// scan began are *not* part of this response. For chat-style
    /// usage where the client wants to keep tailing, treat
    /// `Complete` as "I've drained the snapshot — call me again
    /// (with the returned `cursor`, which still encodes the per-
    /// partition tail) for any new messages." Without this caveat,
    /// a high-volume conversation can race ahead of the scan and
    /// produce messages that the next replay starting fresh would
    /// have to re-discover.
    Complete,
    /// Hit the per-request `limit` before scanning the whole topic.
    /// More messages may exist; resume with `cursor`.
    Limit,
    /// Hit the `timeout_ms` budget before exhausting partitions or
    /// the limit. More messages may exist; resume with `cursor`.
    Timeout,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ReplayConversationResponse {
    pub conversation_id: String,
    pub events_topic: String,
    pub messages: Vec<ReplayMessageEntry>,
    pub exit_reason: ReplayExitReason,
    /// Opaque resume token, always present. On `Limit` and
    /// `Timeout`, pass it back as `cursor` to keep paginating the
    /// remainder of the snapshot. On `Complete`, the cursor encodes
    /// the per-partition tail position at scan end — tailing clients
    /// pass it back to a follow-up request to pick up messages
    /// produced after this snapshot. Clients doing a one-shot
    /// drain ignore the cursor when `exit_reason == Complete`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

#[cfg(feature = "bus")]
fn conversation_to_response(c: &acteon_core::Conversation) -> ConversationResponse {
    ConversationResponse {
        conversation_id: c.conversation_id.clone(),
        namespace: c.namespace.clone(),
        tenant: c.tenant.clone(),
        title: c.title.clone(),
        state: c.state,
        participants: c.participants.clone(),
        events_topic: c.effective_events_topic(),
        labels: c.labels.clone(),
        created_at: c.created_at,
        updated_at: c.updated_at,
    }
}

#[cfg(feature = "bus")]
fn conversation_state_str(s: acteon_core::ConversationState) -> String {
    match s {
        acteon_core::ConversationState::Active => "active",
        acteon_core::ConversationState::Resolved => "resolved",
        acteon_core::ConversationState::Archived => "archived",
    }
    .to_string()
}

/// Ensure the shared events topic exists in state + Kafka. Same idea
/// as `ensure_agent_inbox_topic` — first conversation in a tenant
/// provisions the topic, subsequent registrations are no-ops.
#[cfg(feature = "bus")]
async fn ensure_conversation_events_topic(
    state: &AppState,
    namespace: &str,
    tenant: &str,
    events_topic_name: &str,
) -> Result<(), axum::response::Response> {
    // Defense in depth: parse_kafka_name first so an unparseable name
    // can never reach Kafka. Mirrors the agent-inbox check.
    let (parsed_ns, parsed_tenant, leaf_name) =
        parse_kafka_name(events_topic_name).map_err(|msg| {
            (
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse {
                    error: format!("invalid events topic name '{events_topic_name}': {msg}"),
                }),
            )
                .into_response()
        })?;
    if parsed_ns != namespace || parsed_tenant != tenant {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                error: format!(
                    "events topic '{events_topic_name}' crosses tenants: must be under {namespace}.{tenant}"
                ),
            }),
        )
            .into_response());
    }
    let key = StateKey::new(
        namespace.to_string(),
        tenant.to_string(),
        KeyKind::BusTopic,
        events_topic_name,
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
                error: format!("invalid events topic name '{events_topic_name}': {e}"),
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
    // Use check_and_set so two concurrent provision attempts can't
    // both write the topic row. The loser silently no-ops.
    if let Err(e) = store.check_and_set(&key, &body, None).await {
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: e.to_string(),
            }),
        )
            .into_response());
    }
    if let Err(e) = backend.create_topic(&topic).await
        && !matches!(&e, acteon_bus::BusError::TopicAlreadyExists(_))
    {
        tracing::warn!(error = %e, topic = %events_topic_name, "auto-create of conversation events topic returned a non-AlreadyExists error; continuing with state row as canonical");
    }
    Ok(())
}

#[utoipa::path(
    post,
    path = "/v1/bus/conversations",
    tag = "bus",
    request_body = CreateConversationRequest,
    responses(
        (status = 201, description = "Conversation registered", body = ConversationResponse),
        (status = 400, description = "Invalid conversation definition", body = ErrorResponse),
        (status = 409, description = "Conversation already exists", body = ErrorResponse),
        (status = 503, description = "Bus feature disabled", body = ErrorResponse),
    ),
)]
#[allow(clippy::too_many_lines)]
pub async fn register_conversation(
    State(state): State<AppState>,
    #[cfg(feature = "bus")] axum::Extension(identity): axum::Extension<CallerIdentity>,
    ScopedJson(req): ScopedJson<CreateConversationRequest>,
) -> impl IntoResponse {
    #[cfg(feature = "bus")]
    {
        if state.bus_backend.is_none() {
            return service_unavailable("bus feature not enabled");
        }
        if let Err(resp) = authorize_bus_op(
            &identity,
            &req.tenant,
            &req.namespace,
            BusOp::ManageConversation,
        ) {
            return resp;
        }
        if let Err(resp) = validate_user_labels(&req.labels) {
            return resp;
        }
        let mut conv =
            acteon_core::Conversation::new(&req.conversation_id, &req.namespace, &req.tenant);
        conv.title = req.title.clone();
        conv.participants = req.participants.clone();
        conv.events_topic = req.events_topic.clone();
        conv.labels = req.labels.clone();
        if let Err(e) = conv.validate() {
            return (
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse {
                    error: e.to_string(),
                }),
            )
                .into_response();
        }
        // Validate any caller-supplied `events_topic` override before
        // we touch state or Kafka. Fail-closed: an unparseable name
        // (zero or too many dots, no namespace.tenant prefix) MUST
        // be rejected. The earlier `if let Ok(...) && ...` form
        // silently *accepted* unparseable names, which let a tenant
        // produce to arbitrary topics — fixed here.
        if let Some(override_topic) = req.events_topic.as_deref() {
            match parse_kafka_name(override_topic) {
                Ok((topic_ns, topic_t, _)) => {
                    if topic_ns != conv.namespace || topic_t != conv.tenant {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(ErrorResponse {
                                error: format!(
                                    "events topic {override_topic} crosses tenants: must be under {}.{}",
                                    conv.namespace, conv.tenant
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
                            error: format!("events topic '{override_topic}' is invalid: {msg}"),
                        }),
                    )
                        .into_response();
                }
            }
        }
        let events_topic = conv.effective_events_topic();
        if let Err(resp) =
            ensure_conversation_events_topic(&state, &conv.namespace, &conv.tenant, &events_topic)
                .await
        {
            return resp;
        }
        let key = StateKey::new(
            conv.namespace.clone(),
            conv.tenant.clone(),
            KeyKind::BusConversation,
            conv.id(),
        );
        let payload = match serde_json::to_string(&conv) {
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
                            "conversation {}.{}.{} already registered",
                            conv.namespace, conv.tenant, conv.conversation_id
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
        (StatusCode::CREATED, Json(conversation_to_response(&conv))).into_response()
    }
    #[cfg(not(feature = "bus"))]
    {
        let _ = (state, req);
        service_unavailable("bus feature not compiled")
    }
}

#[utoipa::path(
    get,
    path = "/v1/bus/conversations",
    tag = "bus",
    params(ListConversationsParams),
    responses(
        (status = 200, description = "Conversation list", body = ListConversationsResponse),
        (status = 503, description = "Bus feature disabled", body = ErrorResponse),
    ),
)]
pub async fn list_conversations(
    State(state): State<AppState>,
    #[cfg(feature = "bus")] axum::Extension(identity): axum::Extension<CallerIdentity>,
    ScopedQuery(params): ScopedQuery<ListConversationsParams>,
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
            KeyKind::BusConversation,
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
        let convs: Vec<acteon_core::Conversation> = page
            .entries
            .into_iter()
            .filter_map(|(_, v)| serde_json::from_str::<acteon_core::Conversation>(&v).ok())
            .filter(|c| params.namespace.as_deref().is_none_or(|n| c.namespace == n))
            .filter(|c| params.tenant.as_deref().is_none_or(|t| c.tenant == t))
            .filter(|c| {
                params
                    .state
                    .as_deref()
                    .is_none_or(|s| conversation_state_str(c.state).eq_ignore_ascii_case(s))
            })
            .filter(|c| {
                params
                    .participant
                    .as_deref()
                    .is_none_or(|p| c.participants.iter().any(|x| x == p))
            })
            .filter(|c| identity.is_authorized(&c.tenant, &c.namespace, "bus", "conversation"))
            .collect();
        let responses: Vec<ConversationResponse> =
            convs.iter().map(conversation_to_response).collect();
        let count = responses.len();
        (
            StatusCode::OK,
            Json(ListConversationsResponse {
                conversations: responses,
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
    path = "/v1/bus/conversations/{conversation_id}",
    tag = "bus",
    params(
        ("conversation_id" = String, Path),
    ),
    responses(
        (status = 200, description = "Conversation detail", body = ConversationResponse),
        (status = 404, description = "Conversation not found", body = ErrorResponse),
        (status = 503, description = "Bus feature disabled", body = ErrorResponse),
    ),
)]
pub async fn get_conversation(
    State(state): State<AppState>,
    #[cfg(feature = "bus")] axum::Extension(identity): axum::Extension<CallerIdentity>,
    crate::auth::context::ScopedPath((namespace, tenant, conversation_id)): crate::auth::context::ScopedPath<(String, String, String)>,
) -> impl IntoResponse {
    #[cfg(feature = "bus")]
    {
        if state.bus_backend.is_none() {
            return service_unavailable("bus feature not enabled");
        }
        if let Err(resp) = authorize_bus_op(&identity, &tenant, &namespace, BusOp::ConversationRead)
        {
            return resp;
        }
        match load_conversation(&state, &namespace, &tenant, &conversation_id).await {
            Ok(c) => (StatusCode::OK, Json(conversation_to_response(&c))).into_response(),
            Err(resp) => resp,
        }
    }
    #[cfg(not(feature = "bus"))]
    {
        let _ = (state, namespace, tenant, conversation_id);
        service_unavailable("bus feature not compiled")
    }
}

#[utoipa::path(
    put,
    path = "/v1/bus/conversations/{conversation_id}",
    tag = "bus",
    request_body = UpdateConversationRequest,
    params(
        ("conversation_id" = String, Path),
    ),
    responses(
        (status = 200, description = "Conversation updated", body = ConversationResponse),
        (status = 400, description = "Invalid update", body = ErrorResponse),
        (status = 404, description = "Conversation not found", body = ErrorResponse),
        (status = 503, description = "Bus feature disabled", body = ErrorResponse),
    ),
)]
pub async fn update_conversation(
    State(state): State<AppState>,
    #[cfg(feature = "bus")] axum::Extension(identity): axum::Extension<CallerIdentity>,
    crate::auth::context::ScopedPath((namespace, tenant, conversation_id)): crate::auth::context::ScopedPath<(String, String, String)>,
    Json(req): Json<UpdateConversationRequest>,
) -> impl IntoResponse {
    #[cfg(feature = "bus")]
    {
        if state.bus_backend.is_none() {
            return service_unavailable("bus feature not enabled");
        }
        if let Err(resp) =
            authorize_bus_op(&identity, &tenant, &namespace, BusOp::ManageConversation)
        {
            return resp;
        }
        let key = StateKey::new(
            namespace.clone(),
            tenant.clone(),
            KeyKind::BusConversation,
            &conversation_id,
        );
        let missing = format!("conversation {namespace}.{tenant}.{conversation_id} not found");
        if let Some(labels) = &req.labels
            && let Err(resp) = validate_user_labels(labels)
        {
            return resp;
        }
        let req_title = req.title.clone();
        let req_participants = req.participants.clone();
        let req_labels = req.labels.clone();
        let result = cas_update::<acteon_core::Conversation, _>(&state, &key, &missing, |conv| {
            // Archived threads are immutable. Allowing edits to title /
            // participants / labels after archive would undermine the
            // audit trail (the participant list is the ACL gate at
            // append time; rewriting it post-archive would let an
            // operator silently change who *appeared* to have access
            // to a closed thread). Operators who need a different
            // shape should reopen via /transition first.
            if !conv.accepts_messages() {
                return Err((
                    StatusCode::BAD_REQUEST,
                    Json(ErrorResponse {
                        error: format!(
                            "conversation {} is archived; reopen via /transition before updating",
                            conv.conversation_id
                        ),
                    }),
                )
                    .into_response());
            }
            if let Some(t) = req_title.clone() {
                conv.title = Some(t);
            }
            if let Some(p) = req_participants.clone() {
                conv.participants = p;
            }
            if let Some(l) = req_labels.clone() {
                conv.labels = l;
            }
            conv.updated_at = Utc::now();
            conv.validate().map_err(|e| {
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
            Ok(conv) => (StatusCode::OK, Json(conversation_to_response(&conv))).into_response(),
            Err(resp) => resp,
        }
    }
    #[cfg(not(feature = "bus"))]
    {
        let _ = (state, namespace, tenant, conversation_id, req);
        service_unavailable("bus feature not compiled")
    }
}

#[utoipa::path(
    delete,
    path = "/v1/bus/conversations/{conversation_id}",
    tag = "bus",
    params(
        ("conversation_id" = String, Path),
    ),
    responses(
        (status = 204, description = "Conversation deleted"),
        (status = 404, description = "Conversation not found", body = ErrorResponse),
        (status = 503, description = "Bus feature disabled", body = ErrorResponse),
    ),
)]
pub async fn delete_conversation(
    State(state): State<AppState>,
    #[cfg(feature = "bus")] axum::Extension(identity): axum::Extension<CallerIdentity>,
    crate::auth::context::ScopedPath((namespace, tenant, conversation_id)): crate::auth::context::ScopedPath<(String, String, String)>,
) -> impl IntoResponse {
    #[cfg(feature = "bus")]
    {
        if state.bus_backend.is_none() {
            return service_unavailable("bus feature not enabled");
        }
        if let Err(resp) =
            authorize_bus_op(&identity, &tenant, &namespace, BusOp::ManageConversation)
        {
            return resp;
        }
        let key = StateKey::new(
            namespace.clone(),
            tenant.clone(),
            KeyKind::BusConversation,
            &conversation_id,
        );
        let gw = state.gateway.as_ref();
        match gw.state_store().get(&key).await {
            Ok(Some(_)) => {}
            Ok(None) => {
                return (
                    StatusCode::NOT_FOUND,
                    Json(ErrorResponse {
                        error: format!(
                            "conversation {namespace}.{tenant}.{conversation_id} not found"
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
        let _ = (state, namespace, tenant, conversation_id);
        service_unavailable("bus feature not compiled")
    }
}

#[utoipa::path(
    post,
    path = "/v1/bus/conversations/{conversation_id}/transition",
    tag = "bus",
    request_body = ConversationTransitionRequest,
    params(
        ("conversation_id" = String, Path),
    ),
    responses(
        (status = 200, description = "Transition applied", body = ConversationResponse),
        (status = 404, description = "Conversation not found", body = ErrorResponse),
        (status = 409, description = "Illegal transition for current state", body = ErrorResponse),
        (status = 503, description = "Bus feature disabled", body = ErrorResponse),
    ),
)]
pub async fn transition_conversation(
    State(state): State<AppState>,
    #[cfg(feature = "bus")] axum::Extension(identity): axum::Extension<CallerIdentity>,
    crate::auth::context::ScopedPath((namespace, tenant, conversation_id)): crate::auth::context::ScopedPath<(String, String, String)>,
    Json(req): Json<ConversationTransitionRequest>,
) -> impl IntoResponse {
    #[cfg(feature = "bus")]
    {
        if state.bus_backend.is_none() {
            return service_unavailable("bus feature not enabled");
        }
        if let Err(resp) =
            authorize_bus_op(&identity, &tenant, &namespace, BusOp::ManageConversation)
        {
            return resp;
        }
        let key = StateKey::new(
            namespace.clone(),
            tenant.clone(),
            KeyKind::BusConversation,
            &conversation_id,
        );
        let missing = format!("conversation {namespace}.{tenant}.{conversation_id} not found");
        let transition = req.transition;
        let result = cas_update::<acteon_core::Conversation, _>(&state, &key, &missing, |conv| {
            conv.apply_transition(transition).map(|_| ()).map_err(|e| {
                (
                    StatusCode::CONFLICT,
                    Json(ErrorResponse {
                        error: e.to_string(),
                    }),
                )
                    .into_response()
            })
        })
        .await;
        match result {
            Ok(conv) => (StatusCode::OK, Json(conversation_to_response(&conv))).into_response(),
            Err(resp) => resp,
        }
    }
    #[cfg(not(feature = "bus"))]
    {
        let _ = (state, namespace, tenant, conversation_id, req);
        service_unavailable("bus feature not compiled")
    }
}

#[utoipa::path(
    post,
    path = "/v1/bus/conversations/{conversation_id}/messages",
    tag = "bus",
    request_body = AppendConversationMessageRequest,
    params(
        ("conversation_id" = String, Path),
    ),
    responses(
        (status = 200, description = "Message appended", body = AppendConversationMessageResponse),
        (status = 400, description = "Reserved header, invalid sender, or archived conversation", body = ErrorResponse),
        (status = 404, description = "Conversation not found", body = ErrorResponse),
        (status = 503, description = "Bus feature disabled", body = ErrorResponse),
    ),
)]
#[allow(clippy::too_many_lines)]
pub async fn append_conversation_message(
    State(state): State<AppState>,
    #[cfg(feature = "bus")] axum::Extension(identity): axum::Extension<CallerIdentity>,
    crate::auth::context::ScopedPath((namespace, tenant, conversation_id)): crate::auth::context::ScopedPath<(String, String, String)>,
    Json(req): Json<AppendConversationMessageRequest>,
) -> impl IntoResponse {
    #[cfg(feature = "bus")]
    {
        let Some(backend) = state.bus_backend.as_ref() else {
            return service_unavailable("bus feature not enabled");
        };
        if let Err(resp) =
            authorize_bus_op(&identity, &tenant, &namespace, BusOp::ConversationAccess)
        {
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
        let conv = match load_conversation(&state, &namespace, &tenant, &conversation_id).await {
            Ok(c) => c,
            Err(resp) => return resp,
        };
        if !conv.accepts_messages() {
            return (
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse {
                    error: format!(
                        "conversation {}.{}.{} is archived; reopen via /transition to post",
                        conv.namespace, conv.tenant, conv.conversation_id
                    ),
                }),
            )
                .into_response();
        }
        // Phase 10: stamp the grant-derived agent identity onto the
        // request's `sender`. Caller-supplied `sender` must match the
        // bound identity, otherwise reject. The participant-ACL check
        // below then runs against the authenticated identity.
        let mut sender = req.sender.clone();
        if let Err(resp) = override_envelope_sender(&identity, &namespace, &tenant, &mut sender) {
            return resp;
        }
        // Participant ACL: when participants is non-empty, the sender
        // must be present and listed. With Phase 10's grant-derived
        // sender, "absent" means the caller's grant binds no
        // agent_id — which is a 403 on a private thread.
        if !conv.participants.is_empty() {
            match sender.as_deref() {
                Some(s) if conv.participants.iter().any(|p| p == s) => {}
                Some(s) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(ErrorResponse {
                            error: format!(
                                "sender '{s}' is not a participant of conversation {}",
                                conv.conversation_id
                            ),
                        }),
                    )
                        .into_response();
                }
                None => {
                    return (
                        StatusCode::FORBIDDEN,
                        Json(ErrorResponse {
                            error: format!(
                                "conversation {} has a participant ACL; the caller's grant for {}.{} must bind an agent_id on the participant list",
                                conv.conversation_id, conv.namespace, conv.tenant
                            ),
                        }),
                    )
                        .into_response();
                }
            }
        }
        let events_topic = conv.effective_events_topic();
        let topic_key = StateKey::new(
            namespace.clone(),
            tenant.clone(),
            KeyKind::BusTopic,
            &events_topic,
        );
        {
            let gw = state.gateway.as_ref();
            match gw.state_store().get(&topic_key).await {
                Ok(Some(_)) => {}
                Ok(None) => {
                    return (
                        StatusCode::NOT_FOUND,
                        Json(ErrorResponse {
                            error: format!(
                                "events topic {events_topic} is not registered; re-register the conversation or create the topic"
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
        let mut msg = acteon_bus::BusMessage::new(events_topic.clone(), req.payload.clone())
            .with_key(&conv.conversation_id);
        for (k, v) in &req.headers {
            msg = msg.with_header(k.clone(), v.clone());
        }
        msg.headers.insert(
            "acteon.conversation.id".into(),
            conv.conversation_id.clone(),
        );
        if let Some(s) = &sender {
            msg.headers
                .insert("acteon.conversation.sender".into(), s.clone());
        }
        match backend.produce(msg).await {
            Ok(receipt) => {
                // Bump `updated_at` so list APIs and UI sorts by
                // activity reflect that the thread is alive. Uses CAS
                // so a concurrent transition can't be silently dropped
                // here. Best-effort: a CAS contention failure leaves
                // the timestamp stale but the message itself is
                // already on Kafka, so we don't fail the append.
                let conv_id = conv.conversation_id.clone();
                let conv_key = StateKey::new(
                    namespace.clone(),
                    tenant.clone(),
                    KeyKind::BusConversation,
                    &conv_id,
                );
                let bump = cas_update::<acteon_core::Conversation, _>(
                    &state,
                    &conv_key,
                    "conversation gone",
                    |c| {
                        c.updated_at = Utc::now();
                        Ok(())
                    },
                )
                .await;
                if let Err(_resp) = bump {
                    // Fail-open: the message is already on Kafka so we
                    // don't fail the response, but the state row is now
                    // stale relative to thread activity (UI sort by
                    // `updated_at` will misrank). `warn!` so operators
                    // notice if this becomes chronic — it usually
                    // means either the state store is unreachable or
                    // a single conversation is taking sustained CAS
                    // contention beyond `MAX_CAS_RETRY_ATTEMPTS`.
                    tracing::warn!(
                        conversation_id = %conv_id,
                        "conversation updated_at bump failed (CAS contention exhausted or backend error); message was produced successfully but list/sort will see a stale timestamp",
                    );
                }
                (
                    StatusCode::OK,
                    Json(AppendConversationMessageResponse {
                        events_topic: receipt.topic,
                        conversation_id: conv_id,
                        partition: receipt.partition,
                        offset: receipt.offset,
                        produced_at: receipt.timestamp,
                    }),
                )
                    .into_response()
            }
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
        let _ = (state, namespace, tenant, conversation_id, req);
        service_unavailable("bus feature not compiled")
    }
}

#[utoipa::path(
    get,
    path = "/v1/bus/conversations/{conversation_id}/messages",
    tag = "bus",
    params(
        ("conversation_id" = String, Path),
        ReplayConversationParams,
    ),
    responses(
        (status = 200, description = "Thread replay", body = ReplayConversationResponse),
        (status = 404, description = "Conversation not found", body = ErrorResponse),
        (status = 503, description = "Bus feature disabled", body = ErrorResponse),
    ),
)]
#[allow(clippy::too_many_lines)]
pub async fn replay_conversation_messages(
    State(state): State<AppState>,
    #[cfg(feature = "bus")] axum::Extension(identity): axum::Extension<CallerIdentity>,
    crate::auth::context::ScopedPath((namespace, tenant, conversation_id)): crate::auth::context::ScopedPath<(String, String, String)>,
    Query(params): Query<ReplayConversationParams>,
) -> impl IntoResponse {
    #[cfg(feature = "bus")]
    {
        let Some(backend) = state.bus_backend.clone() else {
            return service_unavailable("bus feature not enabled");
        };
        if let Err(resp) = authorize_bus_op(&identity, &tenant, &namespace, BusOp::ConversationRead)
        {
            return resp;
        }
        let conv = match load_conversation(&state, &namespace, &tenant, &conversation_id).await {
            Ok(c) => c,
            Err(resp) => return resp,
        };
        // Read-side participant ACL. Without this, any caller with
        // the tenant grant could replay a private thread by id.
        // Phase 10: agent identity is grant-derived now, not from a
        // caller-supplied URL parameter. The helper resolves the
        // `agent_id` bound to the caller's grant for this conv's
        // (namespace, tenant) and enforces the participant ACL
        // against it.
        if let Err(resp) = enforce_conversation_read_acl(&identity, &conv) {
            return resp;
        }
        let limit = params.limit.unwrap_or(200).min(1000);
        let timeout_ms = params.timeout_ms.unwrap_or(1500);
        let events_topic = conv.effective_events_topic();
        // Capture per-partition high-water marks at scan start so we
        // can report `Complete` when the tracked offsets reach them.
        // Without this, an `assign()`-based scan never naturally
        // ends — Kafka holds the stream open waiting for new records,
        // and we'd have no way to distinguish "drained" from "took a
        // 1.5s nap on a quiet topic."
        let watermarks = match backend.scan_topic_watermarks(&events_topic).await {
            Ok(w) => w,
            Err(acteon_bus::BusError::TopicNotFound(_)) => {
                return (
                    StatusCode::NOT_FOUND,
                    Json(ErrorResponse {
                        error: format!("events topic {events_topic} not found"),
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
        };
        // Resume from the cursor if one was provided; otherwise start
        // at earliest/latest per `from`. `from` is ignored when
        // `cursor` is set so a paginating client doesn't accidentally
        // restart the scan.
        let scan_from = match (&params.cursor, params.from.as_deref()) {
            (Some(cursor_str), _) => match decode_replay_cursor(cursor_str) {
                Ok(offsets) => acteon_bus::ScanFrom::FromOffsets(offsets),
                Err(msg) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(ErrorResponse {
                            error: format!("invalid replay cursor: {msg}"),
                        }),
                    )
                        .into_response();
                }
            },
            (None, Some("latest")) => acteon_bus::ScanFrom::Latest,
            (None, Some("earliest") | None) => acteon_bus::ScanFrom::Earliest,
            (None, Some(other)) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(ErrorResponse {
                        error: format!("unknown 'from' value '{other}' (expected earliest|latest)"),
                    }),
                )
                    .into_response();
            }
        };
        // Pre-seed the per-partition offset tracker so that *if* the
        // scan exits without consuming any record on a given
        // partition (timeout, or no matches), the cursor still
        // points at a sensible resume position. Without this, an
        // empty `Latest` scan returned `cursor = "{}"`, which
        // decoded back to `ScanFrom::FromOffsets({})` — an empty TPL
        // — and the caller's polling loop would never see a new
        // message. We use `start - 1` because the kafka backend
        // resumes at `last_seen + 1`.
        //
        // For `Earliest`, seed all known partitions with `-1` →
        // resume at offset 0.
        // For `Latest`, seed each partition with `hwm - 1` → resume
        // at `hwm` (next-to-be-produced).
        // For `FromOffsets(map)`, copy the caller's positions and
        // fill any partitions absent from the map with `hwm - 1`
        // (the contract is "caller has already drained them").
        let mut last_offsets: std::collections::BTreeMap<i32, i64> =
            std::collections::BTreeMap::new();
        match &scan_from {
            acteon_bus::ScanFrom::Earliest => {
                for &p in watermarks.high_water_marks.keys() {
                    last_offsets.insert(p, -1);
                }
            }
            acteon_bus::ScanFrom::Latest => {
                for (&p, &hwm) in &watermarks.high_water_marks {
                    last_offsets.insert(p, hwm - 1);
                }
            }
            acteon_bus::ScanFrom::FromOffsets(map) => {
                for (&p, &off) in map {
                    last_offsets.insert(p, off);
                }
                for (&p, &hwm) in &watermarks.high_water_marks {
                    last_offsets.entry(p).or_insert(hwm - 1);
                }
            }
        }
        // `scan_topic` uses Kafka's `assign()` rather than dynamic
        // consumer-group subscribe — no `__consumer_offsets` rows are
        // created so repeated replays don't accumulate dead groups in
        // the cluster.
        let mut stream = match backend.scan_topic(&events_topic, scan_from).await {
            Ok(s) => s,
            Err(acteon_bus::BusError::TopicNotFound(_)) => {
                return (
                    StatusCode::NOT_FOUND,
                    Json(ErrorResponse {
                        error: format!("events topic {events_topic} not found"),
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
        };
        let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
        let mut messages: Vec<ReplayMessageEntry> = Vec::new();
        // `last_offsets` was pre-seeded above. The loop bumps each
        // partition's entry on every record physically read so the
        // cursor reflects scan position rather than per-conversation
        // position.
        // Each branch terminates the loop with an explicit reason;
        // `loop { break <value>; }` lets the compiler prove
        // exhaustiveness without an unread initial value.
        // Fetch `limit + 1` so we can distinguish "exactly `limit`
        // messages exist" from "more exist" (the latter yields
        // `Limit`). Yield to the scheduler every `SCAN_YIELD_EVERY`
        // skipped records (those that belong to other conversations
        // on the shared events topic) so a busy tenant can't starve
        // other tasks on a single-threaded executor.
        let mut replay_skipped: u32 = 0;
        let exit_reason: ReplayExitReason = loop {
            if messages.len() > limit {
                messages.truncate(limit);
                break ReplayExitReason::Limit;
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                break ReplayExitReason::Timeout;
            }
            // Detect end-of-stream by comparing every partition's
            // tracked offset against its captured high-water mark.
            // `hwm - 1` is "last produced offset" (Kafka's `hwm` is
            // "next-to-be-produced"), so the partition is drained
            // when `last_offset >= hwm - 1`. Empty partitions
            // (hwm == 0) are trivially drained.
            let drained =
                watermarks
                    .high_water_marks
                    .iter()
                    .all(|(p, hwm)| match last_offsets.get(p) {
                        _ if *hwm == 0 => true,
                        Some(seen) => *seen >= *hwm - 1,
                        None => false,
                    });
            if drained {
                break ReplayExitReason::Complete;
            }
            let remaining = deadline - now;
            tokio::select! {
                next = stream.next() => {
                    match next {
                        Some(Ok(msg)) => {
                            let p = msg.partition.unwrap_or(0);
                            let off = msg.offset.unwrap_or(0);
                            // Always advance the per-partition cursor,
                            // even when the message belongs to a
                            // different conversation; a future
                            // pagination must skip past every record
                            // we've physically read.
                            last_offsets
                                .entry(p)
                                .and_modify(|e| {
                                    if off > *e {
                                        *e = off;
                                    }
                                })
                                .or_insert(off);
                            let belongs = msg
                                .headers
                                .get("acteon.conversation.id")
                                .is_some_and(|v| v == &conv.conversation_id);
                            if !belongs {
                                replay_skipped = replay_skipped.wrapping_add(1);
                                if replay_skipped.is_multiple_of(SCAN_YIELD_EVERY) {
                                    tokio::task::yield_now().await;
                                }
                                continue;
                            }
                            messages.push(ReplayMessageEntry {
                                partition: p,
                                offset: off,
                                key: msg.key.clone(),
                                payload: msg.payload.clone(),
                                headers: msg.headers.clone(),
                                timestamp: msg.timestamp.unwrap_or_else(Utc::now),
                            });
                        }
                        Some(Err(_)) | None => {
                            // Stream ended unexpectedly — not at the
                            // high-water mark, but no more messages
                            // from the backend. Treat as a partial
                            // result so the client paginates; safer
                            // than silently lying about completeness.
                            break ReplayExitReason::Timeout;
                        }
                    }
                }
                () = tokio::time::sleep(remaining) => {
                    break ReplayExitReason::Timeout;
                }
            }
        };
        // Always emit a cursor — even on `Complete`. The
        // `Complete` cursor encodes the per-partition tail at scan
        // end, so a tailing client can immediately re-poll to pick
        // up messages produced after this snapshot. Clients that
        // genuinely just want a one-shot drain ignore the cursor
        // when `exit_reason == Complete`.
        let cursor = Some(encode_replay_cursor(&last_offsets));
        (
            StatusCode::OK,
            Json(ReplayConversationResponse {
                conversation_id: conv.conversation_id,
                events_topic,
                messages,
                exit_reason,
                cursor,
            }),
        )
            .into_response()
    }
    #[cfg(not(feature = "bus"))]
    {
        let _ = (state, namespace, tenant, conversation_id, params);
        service_unavailable("bus feature not compiled")
    }
}

/// Direct `StateKey` lookup of a conversation record.
#[cfg(feature = "bus")]
pub(super) async fn load_conversation(
    state: &AppState,
    namespace: &str,
    tenant: &str,
    conversation_id: &str,
) -> Result<acteon_core::Conversation, axum::response::Response> {
    let key = StateKey::new(
        namespace.to_string(),
        tenant.to_string(),
        KeyKind::BusConversation,
        conversation_id.to_string(),
    );
    let gw = state.gateway.as_ref();
    match gw.state_store().get(&key).await {
        Ok(Some(raw)) => serde_json::from_str::<acteon_core::Conversation>(&raw).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: format!(
                        "corrupt conversation record for {namespace}.{tenant}.{conversation_id}: {e}"
                    ),
                }),
            )
                .into_response()
        }),
        Ok(None) => Err((
            StatusCode::NOT_FOUND,
            Json(ErrorResponse {
                error: format!("conversation {namespace}.{tenant}.{conversation_id} not found"),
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
