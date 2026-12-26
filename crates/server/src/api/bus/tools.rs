use super::*;

// =============================================================================
// Phase 6a: tool-call envelopes layered on conversation messages
// =============================================================================

/// Body of `POST /v1/bus/conversations/{ns}/{t}/{id}/tool-calls`.
/// Wraps a [`acteon_core::ToolCall`] and produces a conversation
/// message with envelope kind `"tool_call"`. The bus stamps routing
/// headers (`acteon.envelope.kind`, `acteon.tool.call_id`,
/// `acteon.correlation_id`, `acteon.reply_to`) so subscribers can
/// filter without parsing the payload.
#[derive(Debug, Deserialize, ToSchema)]
pub struct PostToolCallRequest {
    pub call_id: String,
    pub tool: String,
    /// Tool arguments. Free-form JSON; if the events topic is
    /// schema-bound (Phase 3), validation runs at the underlying
    /// publish edge.
    #[schema(value_type = Object)]
    #[serde(default)]
    pub arguments: serde_json::Value,
    /// Optional correlation token, propagated to the eventual
    /// [`PostToolResultRequest`]. Stamped as `acteon.correlation_id`.
    #[serde(default)]
    pub correlation_id: Option<String>,
    /// Override the conversation the matching result should land in.
    /// Empty / null = "same conversation" (the reply lands here).
    /// Stamped as `acteon.reply_to`.
    #[serde(default)]
    pub reply_to: Option<String>,
    /// Sender agent id. Stamped as both
    /// `acteon.conversation.sender` and on the envelope.
    #[serde(default)]
    pub sender: Option<String>,
    /// Free-form tool metadata. Bounded by the publish path's label
    /// caps (max 32 entries / 256B keys / 4KB values).
    #[serde(default)]
    pub metadata: HashMap<String, String>,
    /// Phase 6c: gate this tool-call behind a human-in-the-loop
    /// approval. When true, the envelope is parked in state under a
    /// `BusApproval` row and the response is `202 Accepted` with the
    /// approval id; the matching Kafka record only lands after a
    /// `POST /v1/bus/approvals/{ns}/{t}/{id}/approve`. Default false.
    #[serde(default)]
    pub require_approval: bool,
    /// Free-form rationale for the approval request. Required by
    /// some operator UX, optional in the API. Capped at
    /// `MAX_APPROVAL_NOTE_BYTES` (4 KB). Ignored when
    /// `require_approval` is false.
    #[serde(default)]
    pub approval_reason: Option<String>,
    /// Override the default approval TTL (24h). Capped at 7d. Ignored
    /// when `require_approval` is false.
    #[serde(default)]
    pub approval_ttl_ms: Option<u64>,
}

/// Body of `POST /v1/bus/conversations/{ns}/{t}/{id}/tool-results`.
#[derive(Debug, Deserialize, ToSchema)]
pub struct PostToolResultRequest {
    pub call_id: String,
    pub status: acteon_core::ToolResultStatus,
    #[schema(value_type = Object)]
    #[serde(default)]
    pub output: serde_json::Value,
    #[serde(default)]
    pub error_message: Option<String>,
    #[serde(default)]
    pub correlation_id: Option<String>,
    #[serde(default)]
    pub sender: Option<String>,
    #[serde(default)]
    pub metadata: HashMap<String, String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ToolEnvelopeReceipt {
    pub events_topic: String,
    pub conversation_id: String,
    pub call_id: String,
    pub partition: i32,
    pub offset: i64,
    pub produced_at: DateTime<Utc>,
    /// Opaque resume cursor encoding `{partition: offset}`. Pass it
    /// back to `GET /v1/bus/tool-calls/{...}/result` as `?cursor=`
    /// so the lookup scans only messages produced *after* this
    /// envelope. Without a cursor, the lookup defaults to scanning
    /// from the tail (which races with the result landing) or has
    /// to do a full-history scan — neither is acceptable on a busy
    /// cluster.
    pub cursor: String,
}

/// Result of a `GET /v1/bus/tool-calls/{ns}/{t}/{call_id}/result` —
/// either the matching [`acteon_core::ToolResult`] envelope plus a
/// few bus coordinates, or a 408 if the timeout elapsed without a
/// match.
#[derive(Debug, Serialize, ToSchema)]
pub struct ToolResultLookupResponse {
    pub call_id: String,
    pub events_topic: String,
    pub conversation_id: String,
    pub partition: i32,
    pub offset: i64,
    pub produced_at: DateTime<Utc>,
    pub result: acteon_core::ToolResult,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct ToolResultLookupParams {
    /// **Required.** The conversation to scan for the matching
    /// result. For `reply_to`-routed flows, set this to the
    /// `reply_to` conversation. Required (rather than defaulting to
    /// the tenant's shared events topic) so a conversation
    /// registered with a custom `events_topic` is scanned at the
    /// right Kafka topic — falling back to the default would have
    /// silently looked at the wrong place.
    pub conversation_id: String,
    /// Resume cursor from the originating
    /// `POST /tool-calls` receipt — encodes the per-partition
    /// offset where the call was produced. Without it, the scan
    /// defaults to `Latest` (cheap on a busy cluster, but races
    /// with the result landing) — passing the receipt's `cursor`
    /// is strongly recommended for production flows.
    #[serde(default)]
    pub cursor: Option<String>,
    /// How long to wait for a matching result. Default 5s; max 30s.
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

/// Envelope-kind header values. Server-stamped so subscribers can
/// route on a single header lookup.
#[cfg(feature = "bus")]
const ENVELOPE_KIND_TOOL_CALL: &str = "tool_call";
#[cfg(feature = "bus")]
const ENVELOPE_KIND_TOOL_RESULT: &str = "tool_result";

/// Helper: stamp the standard envelope routing headers on a
/// `BusMessage`. Reserved `acteon.*` keys are inserted directly
/// (`with_header` strips them on user input by design).
#[cfg(feature = "bus")]
fn stamp_tool_envelope_headers(
    msg: &mut acteon_bus::BusMessage,
    kind: &'static str,
    call_id: &str,
    correlation_id: Option<&str>,
    reply_to: Option<&str>,
) {
    msg.headers
        .insert("acteon.envelope.kind".into(), kind.to_string());
    msg.headers
        .insert("acteon.tool.call_id".into(), call_id.to_string());
    if let Some(c) = correlation_id {
        msg.headers
            .insert("acteon.correlation_id".into(), c.to_string());
    }
    if let Some(r) = reply_to {
        msg.headers.insert("acteon.reply_to".into(), r.to_string());
    }
}

#[utoipa::path(
    post,
    path = "/v1/bus/conversations/{conversation_id}/tool-calls",
    tag = "bus",
    request_body = PostToolCallRequest,
    params(
        ("conversation_id" = String, Path),
    ),
    responses(
        (status = 200, description = "Tool-call envelope appended", body = ToolEnvelopeReceipt),
        (status = 400, description = "Invalid envelope, sender ACL, or archived conversation", body = ErrorResponse),
        (status = 404, description = "Conversation not found", body = ErrorResponse),
        (status = 503, description = "Bus feature disabled", body = ErrorResponse),
    ),
)]
pub async fn post_tool_call(
    State(state): State<AppState>,
    #[cfg(feature = "bus")] axum::Extension(identity): axum::Extension<CallerIdentity>,
    crate::auth::context::ScopedPath((namespace, tenant, conversation_id)): crate::auth::context::ScopedPath<(String, String, String)>,
    Json(req): Json<PostToolCallRequest>,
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
        let mut envelope = match build_validated_tool_call(&req) {
            Ok(e) => e,
            Err(resp) => return resp,
        };
        let conv = match load_conversation(&state, &namespace, &tenant, &conversation_id).await {
            Ok(c) => c,
            Err(resp) => return resp,
        };
        if let Err(resp) = enforce_tool_conversation_acl(
            &identity,
            &namespace,
            &tenant,
            &conv,
            &mut envelope.sender,
            "tool calls",
            "tool-call",
        ) {
            return resp;
        }
        let payload = match serde_json::to_value(&envelope) {
            Ok(v) => v,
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
        let events_topic = conv.effective_events_topic();
        if let Err(resp) = validate_payload_against_topic_schema(
            &state,
            &conv.namespace,
            &conv.tenant,
            &events_topic,
            &payload,
        )
        .await
        {
            return resp;
        }
        if req.require_approval {
            return park_tool_call_for_approval(
                &state,
                &namespace,
                &tenant,
                &conv,
                envelope,
                req.approval_reason.clone(),
                req.approval_ttl_ms,
            )
            .await;
        }
        produce_tool_envelope(
            &state,
            backend,
            ToolEnvelopeProduce {
                namespace: &namespace,
                tenant: &tenant,
                conv,
                events_topic,
                payload,
                envelope_kind: ENVELOPE_KIND_TOOL_CALL,
                call_id: envelope.call_id,
                sender: envelope.sender.as_deref(),
                correlation_id: envelope.correlation_id.as_deref(),
                reply_to: envelope.reply_to.as_deref(),
            },
        )
        .await
    }
    #[cfg(not(feature = "bus"))]
    {
        let _ = (state, namespace, tenant, conversation_id, req);
        service_unavailable("bus feature not compiled")
    }
}

#[cfg(feature = "bus")]
fn build_validated_tool_call(
    req: &PostToolCallRequest,
) -> Result<acteon_core::ToolCall, axum::response::Response> {
    let mut envelope = acteon_core::ToolCall::new(&req.call_id, &req.tool, req.arguments.clone());
    envelope.correlation_id.clone_from(&req.correlation_id);
    envelope.reply_to.clone_from(&req.reply_to);
    envelope.sender.clone_from(&req.sender);
    envelope.metadata.clone_from(&req.metadata);
    if let Err(e) = envelope.validate() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                error: e.to_string(),
            }),
        )
            .into_response());
    }
    validate_user_labels(&envelope.metadata)?;
    Ok(envelope)
}

#[cfg(feature = "bus")]
fn enforce_tool_conversation_acl(
    identity: &CallerIdentity,
    namespace: &str,
    tenant: &str,
    conv: &acteon_core::Conversation,
    sender: &mut Option<String>,
    plural_kind: &str,
    singular_kind: &str,
) -> Result<(), axum::response::Response> {
    if !conv.accepts_messages() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                error: format!(
                    "conversation {} is archived; reopen via /transition before posting {plural_kind}",
                    conv.conversation_id
                ),
            }),
        )
            .into_response());
    }
    override_envelope_sender(identity, namespace, tenant, sender)?;
    if !conv.participants.is_empty() {
        match sender.as_deref() {
            Some(s) if conv.participants.iter().any(|p| p == s) => {}
            Some(s) => {
                return Err((
                    StatusCode::BAD_REQUEST,
                    Json(ErrorResponse {
                        error: format!(
                            "sender '{s}' is not a participant of conversation {}",
                            conv.conversation_id
                        ),
                    }),
                )
                    .into_response());
            }
            None => {
                return Err((
                    StatusCode::BAD_REQUEST,
                    Json(ErrorResponse {
                        error: format!(
                            "conversation {} has a participant ACL; {singular_kind} sender is required",
                            conv.conversation_id
                        ),
                    }),
                )
                    .into_response());
            }
        }
    }
    Ok(())
}

#[cfg(feature = "bus")]
struct ToolEnvelopeProduce<'a> {
    namespace: &'a str,
    tenant: &'a str,
    conv: acteon_core::Conversation,
    events_topic: String,
    payload: serde_json::Value,
    envelope_kind: &'static str,
    call_id: String,
    sender: Option<&'a str>,
    correlation_id: Option<&'a str>,
    reply_to: Option<&'a str>,
}

#[cfg(feature = "bus")]
async fn produce_tool_envelope(
    state: &AppState,
    backend: &acteon_bus::SharedBackend,
    req: ToolEnvelopeProduce<'_>,
) -> axum::response::Response {
    let ToolEnvelopeProduce {
        namespace,
        tenant,
        conv,
        events_topic,
        payload,
        envelope_kind,
        call_id,
        sender,
        correlation_id,
        reply_to,
    } = req;
    let mut msg =
        acteon_bus::BusMessage::new(events_topic, payload).with_key(&conv.conversation_id);
    msg.headers.insert(
        "acteon.conversation.id".into(),
        conv.conversation_id.clone(),
    );
    if let Some(s) = sender {
        msg.headers
            .insert("acteon.conversation.sender".into(), s.to_owned());
    }
    stamp_tool_envelope_headers(&mut msg, envelope_kind, &call_id, correlation_id, reply_to);
    match backend.produce(msg).await {
        Ok(receipt) => {
            let mut cursor_map = std::collections::BTreeMap::new();
            cursor_map.insert(receipt.partition, receipt.offset);
            let cursor = encode_replay_cursor(&cursor_map);
            let conv_id_for_bump = conv.conversation_id.clone();
            let resp = (
                StatusCode::OK,
                Json(ToolEnvelopeReceipt {
                    events_topic: receipt.topic,
                    conversation_id: conv.conversation_id,
                    call_id,
                    partition: receipt.partition,
                    offset: receipt.offset,
                    produced_at: receipt.timestamp,
                    cursor,
                }),
            );
            let bump_key = StateKey::new(
                namespace.to_owned(),
                tenant.to_owned(),
                KeyKind::BusConversation,
                &conv_id_for_bump,
            );
            let bump = cas_update::<acteon_core::Conversation, _>(
                state,
                &bump_key,
                "conversation gone",
                |c| {
                    c.updated_at = Utc::now();
                    Ok(())
                },
            )
            .await;
            if bump.is_err() {
                tracing::warn!(
                    conversation_id = %conv_id_for_bump,
                    "tool-envelope produced but conversation updated_at bump failed (CAS contention exhausted or backend error); list/sort will see a stale timestamp",
                );
            }
            resp.into_response()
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

#[utoipa::path(
    post,
    path = "/v1/bus/conversations/{conversation_id}/tool-results",
    tag = "bus",
    request_body = PostToolResultRequest,
    params(
        ("conversation_id" = String, Path),
    ),
    responses(
        (status = 200, description = "Tool-result envelope appended", body = ToolEnvelopeReceipt),
        (status = 400, description = "Invalid envelope or archived conversation", body = ErrorResponse),
        (status = 404, description = "Conversation not found", body = ErrorResponse),
        (status = 503, description = "Bus feature disabled", body = ErrorResponse),
    ),
)]
pub async fn post_tool_result(
    State(state): State<AppState>,
    #[cfg(feature = "bus")] axum::Extension(identity): axum::Extension<CallerIdentity>,
    crate::auth::context::ScopedPath((namespace, tenant, conversation_id)): crate::auth::context::ScopedPath<(String, String, String)>,
    Json(req): Json<PostToolResultRequest>,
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
        let mut envelope = acteon_core::ToolResult {
            call_id: req.call_id.clone(),
            status: req.status,
            output: req.output.clone(),
            error_message: req.error_message.clone(),
            correlation_id: req.correlation_id.clone(),
            sender: req.sender.clone(),
            metadata: req.metadata.clone(),
            created_at: Utc::now(),
        };
        if let Err(e) = envelope.validate() {
            return (
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse {
                    error: e.to_string(),
                }),
            )
                .into_response();
        }
        if let Err(resp) = validate_user_labels(&envelope.metadata) {
            return resp;
        }
        let conv = match load_conversation(&state, &namespace, &tenant, &conversation_id).await {
            Ok(c) => c,
            Err(resp) => return resp,
        };
        if let Err(resp) = enforce_tool_conversation_acl(
            &identity,
            &namespace,
            &tenant,
            &conv,
            &mut envelope.sender,
            "tool results",
            "tool-result",
        ) {
            return resp;
        }
        let payload = match serde_json::to_value(&envelope) {
            Ok(v) => v,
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
        let events_topic = conv.effective_events_topic();
        if let Err(resp) = validate_payload_against_topic_schema(
            &state,
            &conv.namespace,
            &conv.tenant,
            &events_topic,
            &payload,
        )
        .await
        {
            return resp;
        }
        produce_tool_envelope(
            &state,
            backend,
            ToolEnvelopeProduce {
                namespace: &namespace,
                tenant: &tenant,
                conv,
                events_topic,
                payload,
                envelope_kind: ENVELOPE_KIND_TOOL_RESULT,
                call_id: envelope.call_id,
                sender: envelope.sender.as_deref(),
                correlation_id: envelope.correlation_id.as_deref(),
                reply_to: None,
            },
        )
        .await
    }
    #[cfg(not(feature = "bus"))]
    {
        let _ = (state, namespace, tenant, conversation_id, req);
        service_unavailable("bus feature not compiled")
    }
}

#[utoipa::path(
    get,
    path = "/v1/bus/tool-calls/{call_id}/result",
    tag = "bus",
    params(
        ("call_id" = String, Path),
        ToolResultLookupParams,
    ),
    responses(
        (status = 200, description = "Matching tool result", body = ToolResultLookupResponse),
        (status = 408, description = "Timed out before a matching result arrived", body = ErrorResponse),
        (status = 404, description = "Events topic not found", body = ErrorResponse),
        (status = 503, description = "Bus feature disabled", body = ErrorResponse),
    ),
)]
pub async fn lookup_tool_result(
    State(state): State<AppState>,
    #[cfg(feature = "bus")] axum::Extension(identity): axum::Extension<CallerIdentity>,
    crate::auth::context::ScopedPath((namespace, tenant, call_id)): crate::auth::context::ScopedPath<(String, String, String)>,
    Query(params): Query<ToolResultLookupParams>,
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
        if let Err(e) = acteon_core::ToolCall::validate_id_field("call_id", &call_id) {
            return (
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse {
                    error: e.to_string(),
                }),
            )
                .into_response();
        }
        let conv =
            match load_conversation(&state, &namespace, &tenant, &params.conversation_id).await {
                Ok(c) => c,
                Err(resp) => return resp,
            };
        if let Err(resp) = enforce_conversation_read_acl(&identity, &conv) {
            return resp;
        }
        let events_topic = conv.effective_events_topic();
        let timeout_ms = params.timeout_ms.unwrap_or(5_000).min(30_000);
        let scan_from = match &params.cursor {
            Some(c) => match decode_replay_cursor(c) {
                Ok(offsets) => acteon_bus::ScanFrom::FromOffsets(offsets),
                Err(msg) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(ErrorResponse {
                            error: format!("invalid lookup cursor: {msg}"),
                        }),
                    )
                        .into_response();
                }
            },
            None => acteon_bus::ScanFrom::Latest,
        };
        let stream = match backend.scan_topic(&events_topic, scan_from).await {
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
        scan_for_tool_result(
            stream,
            events_topic,
            &conv.conversation_id,
            &call_id,
            timeout_ms,
        )
        .await
    }
    #[cfg(not(feature = "bus"))]
    {
        let _ = (state, namespace, tenant, call_id, params);
        service_unavailable("bus feature not compiled")
    }
}

#[cfg(feature = "bus")]
async fn scan_for_tool_result(
    mut stream: acteon_bus::SubscribeStream,
    events_topic: String,
    conversation_id: &str,
    call_id: &str,
    timeout_ms: u64,
) -> axum::response::Response {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
    let mut skipped: u32 = 0;
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return (
                StatusCode::REQUEST_TIMEOUT,
                Json(ErrorResponse {
                    error: format!(
                        "no tool result for call_id '{call_id}' arrived within {timeout_ms}ms"
                    ),
                }),
            )
                .into_response();
        }
        let remaining = deadline - now;
        tokio::select! {
            next = stream.next() => {
                match next {
                    Some(Ok(msg)) => {
                        let is_result = msg
                            .headers
                            .get("acteon.envelope.kind")
                            .is_some_and(|v| v == ENVELOPE_KIND_TOOL_RESULT);
                        let matches_call = msg
                            .headers
                            .get("acteon.tool.call_id")
                            .is_some_and(|v| v == call_id);
                        let matches_conv = msg
                            .headers
                            .get("acteon.conversation.id")
                            .is_some_and(|v| v == conversation_id);
                        if !is_result || !matches_call || !matches_conv {
                            skipped = skipped.wrapping_add(1);
                            if skipped.is_multiple_of(SCAN_YIELD_EVERY) {
                                tokio::task::yield_now().await;
                            }
                            continue;
                        }
                        let result: acteon_core::ToolResult =
                            match serde_json::from_value(msg.payload.clone()) {
                                Ok(r) => r,
                                Err(e) => {
                                    tracing::warn!(
                                        call_id = %call_id,
                                        partition = ?msg.partition,
                                        offset = ?msg.offset,
                                        error = %e,
                                        "skipping malformed tool-result envelope; payload failed to deserialize",
                                    );
                                    continue;
                                }
                            };
                        let conv_id = msg.key.clone().unwrap_or_default();
                        return (
                            StatusCode::OK,
                            Json(ToolResultLookupResponse {
                                call_id: result.call_id.clone(),
                                events_topic,
                                conversation_id: conv_id,
                                partition: msg.partition.unwrap_or(0),
                                offset: msg.offset.unwrap_or(0),
                                produced_at: msg.timestamp.unwrap_or_else(Utc::now),
                                result,
                            }),
                        )
                            .into_response();
                    }
                    Some(Err(_)) | None => {
                        return (
                            StatusCode::REQUEST_TIMEOUT,
                            Json(ErrorResponse {
                                error: format!(
                                    "stream ended without a tool result for call_id '{call_id}'"
                                ),
                            }),
                        )
                            .into_response();
                    }
                }
            }
            () = tokio::time::sleep(remaining) => {
                return (
                    StatusCode::REQUEST_TIMEOUT,
                    Json(ErrorResponse {
                        error: format!(
                            "no tool result for call_id '{call_id}' arrived within {timeout_ms}ms"
                        ),
                    }),
                )
                    .into_response();
            }
        }
    }
}
