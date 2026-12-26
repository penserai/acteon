use super::*;

// =============================================================================
// Request / response DTOs
// =============================================================================

/// Request body for `POST /v1/topics`.
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateTopicRequest {
    pub name: String,
    #[schema(ignore)]
    pub namespace: String,
    #[schema(ignore)]
    pub tenant: String,
    #[serde(default)]
    pub partitions: Option<i32>,
    #[serde(default)]
    pub replication_factor: Option<i16>,
    #[serde(default)]
    pub retention_ms: Option<i64>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub labels: HashMap<String, String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TopicResponse {
    pub name: String,
    pub namespace: String,
    pub tenant: String,
    pub kafka_name: String,
    pub partitions: i32,
    pub replication_factor: i16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retention_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub labels: HashMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema_subject: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<i32>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ListTopicsResponse {
    pub topics: Vec<TopicResponse>,
    pub count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub examined: usize,
    pub index_migration: bool,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct ListTopicsParams {
    #[serde(default)]
    #[param(ignore)]
    pub namespace: Option<String>,
    #[serde(default)]
    #[param(ignore)]
    pub tenant: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub cursor: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct PublishRequest {
    /// Target topic. Either the short `namespace.tenant.name` Kafka
    /// form or the three parts separately.
    #[serde(default)]
    pub topic: Option<String>,
    #[serde(default)]
    #[schema(ignore)]
    pub namespace: Option<String>,
    #[serde(default)]
    #[schema(ignore)]
    pub tenant: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    /// Partition key; messages with the same key land on the same
    /// Kafka partition, preserving ordering per key.
    #[serde(default)]
    pub key: Option<String>,
    /// Free-form JSON payload. Phase 3 will add schema validation.
    #[schema(value_type = Object)]
    pub payload: serde_json::Value,
    /// User-supplied headers. The `acteon.*` prefix is reserved for
    /// server-set metadata; any header with that prefix causes a
    /// `400 Bad Request`.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PublishResponse {
    pub topic: String,
    pub partition: i32,
    pub offset: i64,
    pub produced_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct SubscribeParams {
    /// Topic to subscribe to (Kafka name: `namespace.tenant.name`).
    pub topic: String,
    /// Starting position: `earliest` or `latest` (default).
    #[serde(default)]
    pub from: Option<String>,
}

#[utoipa::path(
    post,
    path = "/v1/bus/topics",
    tag = "bus",
    request_body = CreateTopicRequest,
    responses(
        (status = 201, description = "Topic created", body = TopicResponse),
        (status = 400, description = "Invalid topic name", body = ErrorResponse),
        (status = 409, description = "Topic already exists", body = ErrorResponse),
        (status = 503, description = "Bus feature disabled", body = ErrorResponse),
    ),
)]
pub async fn create_topic(
    State(state): State<AppState>,
    #[cfg(feature = "bus")] axum::Extension(identity): axum::Extension<CallerIdentity>,
    ScopedJson(req): ScopedJson<CreateTopicRequest>,
) -> impl IntoResponse {
    #[cfg(feature = "bus")]
    {
        let Some(backend) = state.bus_backend.as_ref() else {
            return service_unavailable("bus feature not enabled");
        };
        // Enforce tenant scoping: the caller must have a grant covering
        // the `(tenant, namespace, bus, manage)` tuple of the topic they
        // are creating. Without this, a valid caller could create
        // topics under any tenant simply by naming them.
        if let Err(resp) = authorize_bus_op(&identity, &req.tenant, &req.namespace, BusOp::Manage) {
            return resp;
        }
        let topic = match build_and_validate_topic(&req) {
            Ok(topic) => topic,
            Err(resp) => return resp,
        };

        // Persist to state store first so we have a record even if Kafka
        // admin fails — idempotent retries will reconcile.
        let key = StateKey::new(
            topic.namespace.clone(),
            topic.tenant.clone(),
            KeyKind::BusTopic,
            topic.id(),
        );
        if let Err(resp) = reserve_topic_state_row(&state, &key, &topic).await {
            return resp;
        }

        // Now create in Kafka. The backend never auto-adopts a
        // pre-existing topic — silently absorbing an out-of-band topic
        // is both a privilege-escalation vector (any caller who can
        // create topics in this tenant could otherwise "claim" a
        // topic an admin pre-created) and a configuration-drift
        // hazard. Any duplicate surfaces as `TopicAlreadyExists` and
        // becomes a 409 below; operators reconcile explicitly.
        if let Err(e) = backend.create_topic(&topic).await {
            return rollback_and_map_topic_error(&state, &key, &topic, &e).await;
        }

        (StatusCode::CREATED, Json(topic_to_response(&topic))).into_response()
    }
    #[cfg(not(feature = "bus"))]
    {
        let _ = (state, req);
        service_unavailable("bus feature not compiled")
    }
}

#[cfg(feature = "bus")]
fn build_and_validate_topic(req: &CreateTopicRequest) -> Result<Topic, axum::response::Response> {
    let mut topic = Topic::new(&req.name, &req.namespace, &req.tenant);
    if let Some(p) = req.partitions {
        topic.partitions = p;
    }
    if let Some(r) = req.replication_factor {
        topic.replication_factor = r;
    }
    topic.retention_ms = req.retention_ms;
    topic.description.clone_from(&req.description);
    validate_user_labels(&req.labels)?;
    topic.labels.clone_from(&req.labels);
    topic.validate().map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                error: e.to_string(),
            }),
        )
            .into_response()
    })?;
    Ok(topic)
}

#[cfg(feature = "bus")]
async fn reserve_topic_state_row(
    state: &AppState,
    key: &StateKey,
    topic: &Topic,
) -> Result<(), axum::response::Response> {
    let body = serde_json::to_string(topic).map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: "failed to serialize topic".into(),
            }),
        )
            .into_response()
    })?;
    // Atomic conflict check + insert. Two concurrent creates with
    // the same key are guaranteed to see exactly one `true` here;
    // the loser gets `Ok(false)` and a clean 409.
    match state
        .gateway
        .as_ref()
        .state_store()
        .check_and_set(key, &body, None)
        .await
    {
        Ok(true) => Ok(()),
        Ok(false) => Err((
            StatusCode::CONFLICT,
            Json(ErrorResponse {
                error: format!("topic {} already exists", topic.kafka_topic_name()),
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

#[cfg(feature = "bus")]
async fn rollback_and_map_topic_error(
    state: &AppState,
    key: &StateKey,
    topic: &Topic,
    e: &acteon_bus::BusError,
) -> axum::response::Response {
    // Best-effort rollback of the state row on Kafka failure.
    // If the rollback itself fails — e.g. state store temporary outage —
    // Acteon carries a dangling record that doesn't exist (or differs) in
    // Kafka. Log loudly so operators can reconcile.
    if let Err(rollback_err) = state.gateway.as_ref().state_store().delete(key).await {
        tracing::error!(
            key = %key.canonical(),
            kafka_name = %topic.kafka_topic_name(),
            kafka_error = %e,
            rollback_error = %rollback_err,
            "bus: Kafka create_topic failed and state-store rollback also failed — dangling Topic row needs manual cleanup"
        );
    } else {
        tracing::warn!(
            kafka_name = %topic.kafka_topic_name(),
            kafka_error = %e,
            "bus: Kafka create_topic failed; state row rolled back"
        );
    }
    // Duplicate-topic errors get a 409 to match the in-Acteon-state pre-check
    // above; other failures stay as 500.
    let status = if matches!(e, acteon_bus::BusError::TopicAlreadyExists(_)) {
        StatusCode::CONFLICT
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    };
    (
        status,
        Json(ErrorResponse {
            error: format!("kafka create_topic failed: {e}"),
        }),
    )
        .into_response()
}

#[utoipa::path(
    get,
    path = "/v1/bus/topics",
    tag = "bus",
    params(ListTopicsParams),
    responses(
        (status = 200, description = "Topic list", body = ListTopicsResponse),
        (status = 503, description = "Bus feature disabled", body = ErrorResponse),
    ),
)]
pub async fn list_topics(
    State(state): State<AppState>,
    #[cfg(feature = "bus")] axum::Extension(identity): axum::Extension<CallerIdentity>,
    ScopedQuery(params): ScopedQuery<ListTopicsParams>,
) -> impl IntoResponse {
    #[cfg(feature = "bus")]
    {
        if state.bus_backend.is_none() {
            return service_unavailable("bus feature not enabled");
        }
        let gw = state.gateway.as_ref();
        let store = gw.state_store();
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
            store.as_ref(),
            params.namespace.as_deref(),
            params.tenant.as_deref(),
            KeyKind::BusTopic,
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
        // Filter by authorization *after* query filters so a caller
        // scoped to tenant A never sees tenant B's topics even if they
        // pass `?tenant=B`. Wildcard-grant callers see everything.
        let topics: Vec<TopicResponse> = page
            .entries
            .into_iter()
            .filter_map(|(_, v)| serde_json::from_str::<Topic>(&v).ok())
            .filter(|t| {
                params.namespace.as_deref().is_none_or(|n| n == t.namespace)
                    && params.tenant.as_deref().is_none_or(|tn| tn == t.tenant)
                    && identity.is_authorized(&t.tenant, &t.namespace, "bus", "manage")
            })
            .map(|t| topic_to_response(&t))
            .collect();
        let body = ListTopicsResponse {
            count: topics.len(),
            topics,
            next_cursor: page.next_cursor,
            examined: page.examined,
            index_migration: page.index_migration,
        };
        (StatusCode::OK, Json(body)).into_response()
    }
    #[cfg(not(feature = "bus"))]
    {
        let _ = (state, params);
        service_unavailable("bus feature not compiled")
    }
}

#[utoipa::path(
    delete,
    path = "/v1/bus/topics/{kafka_name}",
    tag = "bus",
    responses(
        (status = 204, description = "Topic deleted"),
        (status = 404, description = "Topic not found", body = ErrorResponse),
        (status = 503, description = "Bus feature disabled", body = ErrorResponse),
    ),
)]
pub async fn delete_topic(
    State(state): State<AppState>,
    #[cfg(feature = "bus")] axum::Extension(identity): axum::Extension<CallerIdentity>,
    Path(kafka_name): Path<String>,
) -> impl IntoResponse {
    #[cfg(feature = "bus")]
    {
        let Some(backend) = state.bus_backend.as_ref() else {
            return service_unavailable("bus feature not enabled");
        };
        let (ns, tenant, _) = match parse_kafka_name(&kafka_name) {
            Ok(p) => p,
            Err(msg) => {
                return (StatusCode::BAD_REQUEST, Json(ErrorResponse { error: msg }))
                    .into_response();
            }
        };
        if let Err(resp) = authorize_bus_op(&identity, tenant, ns, BusOp::Manage) {
            return resp;
        }
        let key = StateKey::new(ns, tenant, KeyKind::BusTopic, &kafka_name);

        let gw = state.gateway.as_ref();
        let store = gw.state_store();
        match store.get(&key).await {
            Ok(Some(_)) => {}
            Ok(None) => {
                return (
                    StatusCode::NOT_FOUND,
                    Json(ErrorResponse {
                        error: format!("topic {kafka_name} not found"),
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
        if let Err(e) = store.delete(&key).await {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: e.to_string(),
                }),
            )
                .into_response();
        }

        if let Err(e) = backend.delete_topic(&kafka_name).await {
            tracing::error!(
                kafka_error = %e,
                %kafka_name,
                "bus: Kafka delete_topic failed after state row was removed — orphan topic in Kafka needs manual cleanup"
            );
        }
        StatusCode::NO_CONTENT.into_response()
    }
    #[cfg(not(feature = "bus"))]
    {
        let _ = (state, kafka_name);
        service_unavailable("bus feature not compiled")
    }
}

/// Resolve the topic name, validate publish headers, cross-check explicit
/// namespace/tenant fields, and authorize the caller for `BusOp::Publish`.
#[cfg(feature = "bus")]
fn validate_and_authorize_publish(
    req: &PublishRequest,
    identity: &CallerIdentity,
) -> Result<(String, String, String), axum::response::Response> {
    let topic_name = resolve_topic_name(req).map_err(|msg| {
        (StatusCode::BAD_REQUEST, Json(ErrorResponse { error: msg })).into_response()
    })?;

    // Reject oversized header sets before doing anything else; a
    // misbehaving caller could otherwise saturate the producer's
    // memory or trip Kafka's `message.max.bytes` ceiling.
    validate_user_headers(&req.headers)?;

    // Reject reserved `acteon.*` headers explicitly so callers see a
    // 400 instead of having the header silently dropped by
    // `BusMessage::with_header`.
    if let Some(reserved) = req.headers.keys().find(|k| k.starts_with("acteon.")) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                error: format!(
                    "header '{reserved}' uses the reserved 'acteon.' prefix; those are set by the server"
                ),
            }),
        )
            .into_response());
    }

    // Parse the Kafka name once — we need the tenant + namespace for
    // authorization and for the state-store governance lookup.
    let (ns, tenant, _leaf) = parse_kafka_name(&topic_name).map_err(|msg| {
        (StatusCode::BAD_REQUEST, Json(ErrorResponse { error: msg })).into_response()
    })?;

    // If the caller supplied an explicit (namespace, tenant, name)
    // triple, cross-check against the resolved topic so a caller
    // can't set one in `topic` and another in the triple to sneak
    // past tenant scoping.
    if let (Some(rn), Some(rt)) = (&req.namespace, &req.tenant)
        && (rn != ns || rt != tenant)
    {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                error: "namespace/tenant mismatch between 'topic' and explicit fields".to_string(),
            }),
        )
            .into_response());
    }

    // Tenant scoping: require the caller's grant to cover this
    // topic's (tenant, namespace).
    authorize_bus_op(identity, tenant, ns, BusOp::Publish)?;

    Ok((topic_name.clone(), ns.to_owned(), tenant.to_owned()))
}

/// Governance: require that the topic is registered in state before handing
/// messages to the bus backend.
#[cfg(feature = "bus")]
async fn load_registered_topic(
    state: &AppState,
    ns: &str,
    tenant: &str,
    topic_name: &str,
) -> Result<Topic, axum::response::Response> {
    let topic_key = StateKey::new(ns, tenant, KeyKind::BusTopic, topic_name);
    match state.gateway.state_store().get(&topic_key).await {
        Ok(Some(raw)) => serde_json::from_str::<Topic>(&raw).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: format!("corrupt topic record for {topic_name}: {e}"),
                }),
            )
                .into_response()
        }),
        Ok(None) => Err((
            StatusCode::NOT_FOUND,
            Json(ErrorResponse {
                error: format!(
                    "topic {topic_name} is not registered in Acteon; create it with POST /v1/bus/topics first"
                ),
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

/// Validate `payload` against the topic's bound schema, if one is configured.
#[cfg(feature = "bus")]
async fn validate_publish_schema(
    state: &AppState,
    topic: &Topic,
    payload: &serde_json::Value,
) -> Result<(), axum::response::Response> {
    let (Some(subject), Some(version)) = (&topic.schema_subject, topic.schema_version) else {
        return Ok(());
    };
    ensure_schema_in_validator(state, &topic.namespace, &topic.tenant, subject, version).await?;
    match state.bus_schema_validator.validate(
        &topic.namespace,
        &topic.tenant,
        subject,
        version,
        payload,
    ) {
        Ok(()) => Ok(()),
        Err(acteon_bus::SchemaValidatorError::InvalidPayload(issues)) => Err((
            StatusCode::BAD_REQUEST,
            Json(SchemaValidationErrorResponse {
                error: format!("payload does not match schema '{subject}' v{version}"),
                subject: subject.clone(),
                version,
                issues: issues
                    .into_iter()
                    .map(|i| SchemaValidationIssueDto {
                        path: i.path,
                        message: i.message,
                    })
                    .collect(),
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

#[utoipa::path(
    post,
    path = "/v1/bus/publish",
    tag = "bus",
    request_body = PublishRequest,
    responses(
        (status = 200, description = "Published", body = PublishResponse),
        (status = 400, description = "Invalid topic, reserved header, or schema-validation failure", body = SchemaValidationErrorResponse),
        (status = 404, description = "Topic not found", body = ErrorResponse),
        (status = 503, description = "Bus feature disabled", body = ErrorResponse),
    ),
)]
pub async fn publish(
    State(state): State<AppState>,
    #[cfg(feature = "bus")] axum::Extension(identity): axum::Extension<CallerIdentity>,
    ScopedJson(req): ScopedJson<PublishRequest>,
) -> impl IntoResponse {
    #[cfg(feature = "bus")]
    {
        let Some(backend) = state.bus_backend.as_ref() else {
            return service_unavailable("bus feature not enabled");
        };
        let (topic_name, ns, tenant) = match validate_and_authorize_publish(&req, &identity) {
            Ok(v) => v,
            Err(resp) => return resp,
        };
        let topic = match load_registered_topic(&state, &ns, &tenant, &topic_name).await {
            Ok(t) => t,
            Err(resp) => return resp,
        };
        if let Err(resp) = validate_publish_schema(&state, &topic, &req.payload).await {
            return resp;
        }

        let mut msg = acteon_bus::BusMessage::new(topic_name.clone(), req.payload.clone());
        if let Some(k) = req.key.clone() {
            msg = msg.with_key(k);
        }
        for (k, v) in &req.headers {
            msg = msg.with_header(k.clone(), v.clone());
        }
        match backend.produce(msg).await {
            Ok(receipt) => (
                StatusCode::OK,
                Json(PublishResponse {
                    topic: receipt.topic,
                    partition: receipt.partition,
                    offset: receipt.offset,
                    produced_at: receipt.timestamp,
                }),
            )
                .into_response(),
            Err(acteon_bus::BusError::TopicNotFound(_)) => (
                StatusCode::NOT_FOUND,
                Json(ErrorResponse {
                    error: format!("topic {topic_name} not found"),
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
        let _ = (state, req);
        service_unavailable("bus feature not compiled")
    }
}

#[utoipa::path(
    get,
    path = "/v1/bus/subscribe/{subscription_id}",
    tag = "bus",
    params(SubscribeParams),
    responses(
        (status = 200, description = "SSE stream of bus messages"),
        (status = 404, description = "Topic not found", body = ErrorResponse),
        (status = 503, description = "Bus feature disabled", body = ErrorResponse),
    ),
)]
pub async fn subscribe(
    State(state): State<AppState>,
    #[cfg(feature = "bus")] axum::Extension(identity): axum::Extension<CallerIdentity>,
    Path(subscription_id): Path<String>,
    Query(params): Query<SubscribeParams>,
) -> axum::response::Response {
    #[cfg(feature = "bus")]
    {
        let Some(backend) = state.bus_backend.clone() else {
            return service_unavailable("bus feature not enabled");
        };
        let (ns, tenant, leaf) = match parse_kafka_name(&params.topic) {
            Ok(p) => p,
            Err(msg) => {
                return (StatusCode::BAD_REQUEST, Json(ErrorResponse { error: msg }))
                    .into_response();
            }
        };
        if let Err(resp) = authorize_bus_op(&identity, tenant, ns, BusOp::Subscribe) {
            return resp;
        }
        // The shared conversation events topic multiplexes threads with
        // per-conversation participant ACLs; direct raw topic subscription
        // requires conversation management privileges.
        if leaf == "conversations-events"
            && let Err(resp) = authorize_bus_op(&identity, tenant, ns, BusOp::ManageConversation)
        {
            return resp;
        }
        if subscription_id.starts_with("acteon-live-") {
            return (
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse {
                    error: "reserved consumer group; use receipt sessions".into(),
                }),
            )
                .into_response();
        }
        let from = match params.from.as_deref() {
            Some("earliest") => acteon_bus::StartOffset::Earliest,
            Some("latest") | None => acteon_bus::StartOffset::Latest,
            Some(other) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(ErrorResponse {
                        error: format!("unknown 'from' value '{other}' (expected earliest|latest)"),
                    }),
                )
                    .into_response();
            }
        };
        let topic = params.topic.clone();
        let inner = match backend.subscribe(&topic, &subscription_id, from).await {
            Ok(s) => s,
            Err(acteon_bus::BusError::TopicNotFound(_)) => {
                return (
                    StatusCode::NOT_FOUND,
                    Json(ErrorResponse {
                        error: format!("topic {topic} not found"),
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
        let stream = sse_stream(inner);
        Sse::new(stream)
            .keep_alive(
                KeepAlive::new()
                    .interval(Duration::from_secs(15))
                    .text("keep-alive"),
            )
            .into_response()
    }
    #[cfg(not(feature = "bus"))]
    {
        let _ = (state, subscription_id, params);
        service_unavailable("bus feature not compiled")
    }
}

// =============================================================================
// Helpers
// =============================================================================

#[cfg(feature = "bus")]
fn topic_to_response(t: &Topic) -> TopicResponse {
    TopicResponse {
        name: t.name.clone(),
        namespace: t.namespace.clone(),
        tenant: t.tenant.clone(),
        kafka_name: t.kafka_topic_name(),
        partitions: t.partitions,
        replication_factor: t.replication_factor,
        retention_ms: t.retention_ms,
        description: t.description.clone(),
        labels: t.labels.clone(),
        schema_subject: t.schema_subject.clone(),
        schema_version: t.schema_version,
        created_at: t.created_at,
        updated_at: t.updated_at,
    }
}

#[cfg(feature = "bus")]
fn resolve_topic_name(req: &PublishRequest) -> Result<String, String> {
    if let Some(t) = &req.topic {
        return Ok(t.clone());
    }
    match (&req.namespace, &req.tenant, &req.name) {
        (Some(ns), Some(t), Some(n)) => Ok(format!("{ns}.{t}.{n}")),
        _ => Err("must supply either 'topic' or all of 'namespace', 'tenant', 'name'".to_string()),
    }
}

#[cfg(feature = "bus")]
fn sse_stream(
    inner: acteon_bus::SubscribeStream,
) -> impl Stream<Item = Result<Event, Infallible>> + Send + 'static {
    inner.map(|result| {
        let ev = match result {
            Ok(msg) => {
                let id = msg.offset.unwrap_or_default().to_string();
                let data = serde_json::to_string(&msg).unwrap_or_else(|_| "{}".into());
                Event::default().event("bus.message").id(id).data(data)
            }
            Err(e) => Event::default()
                .event("bus.error")
                .data(format!("{{\"error\":\"{e}\"}}")),
        };
        Ok::<_, Infallible>(ev)
    })
}
