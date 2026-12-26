use super::*;

#[cfg(feature = "bus")]
fn approval_decision_error_response(
    error: &crate::bus_delivery::ApprovalDecisionError,
) -> axum::response::Response {
    let status = match &error {
        crate::bus_delivery::ApprovalDecisionError::Missing => StatusCode::NOT_FOUND,
        crate::bus_delivery::ApprovalDecisionError::InvalidIdentity => StatusCode::BAD_REQUEST,
        crate::bus_delivery::ApprovalDecisionError::Expired(_)
        | crate::bus_delivery::ApprovalDecisionError::Terminal(_)
        | crate::bus_delivery::ApprovalDecisionError::NotPending(_)
        | crate::bus_delivery::ApprovalDecisionError::Conflict => StatusCode::CONFLICT,
        crate::bus_delivery::ApprovalDecisionError::State(_)
        | crate::bus_delivery::ApprovalDecisionError::Decode(_) => {
            StatusCode::INTERNAL_SERVER_ERROR
        }
    };
    (
        status,
        Json(ErrorResponse {
            error: error.to_string(),
        }),
    )
        .into_response()
}

// =============================================================================
// Phase 6c: pre-publish HITL approvals for tool-calls
// =============================================================================

/// Receipt for a parked tool-call awaiting approval (`202 Accepted`
/// shape). The envelope is in state, not on Kafka — `partition` /
/// `offset` are only populated after `approve` commits the row.
#[derive(Debug, Serialize, ToSchema)]
pub struct BusApprovalParkedReceipt {
    pub approval_id: String,
    pub namespace: String,
    pub tenant: String,
    pub conversation_id: String,
    /// `call_id` (or future-variant correlation token) on the
    /// parked envelope, surfaced for log correlation.
    pub correlation_token: String,
    pub status: acteon_core::BusApprovalStatus,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

/// Public-facing view of an approval row. Separate from the on-disk
/// representation so the response shape doesn't leak whatever
/// internal fields the row gains over time.
#[derive(Debug, Serialize, ToSchema)]
pub struct BusApprovalView {
    pub approval_id: String,
    pub namespace: String,
    pub tenant: String,
    /// Why this approval exists — an operator gate on a bus tool-call
    /// (`operator_approval`), or an A2A Task paused on the user
    /// (`user_auth` / `user_input`).
    pub kind: acteon_core::PauseKind,
    /// Conversation the parked envelope targets. `None` for
    /// task-pause approvals.
    pub conversation_id: Option<String>,
    /// The A2A Task this approval pauses. `None` for operator
    /// approvals.
    pub task_id: Option<String>,
    pub correlation_token: String,
    pub envelope_kind: String,
    pub status: acteon_core::BusApprovalStatus,
    pub reason: Option<String>,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub decided_by: Option<String>,
    pub decided_at: Option<DateTime<Utc>>,
    pub decision_note: Option<String>,
    pub produced_partition: Option<i32>,
    pub produced_offset: Option<i64>,
    pub produced_at: Option<DateTime<Utc>>,
    /// Validation refusal requiring repair and an explicit approve retry.
    pub delivery_error: Option<String>,
    /// Full envelope payload for operator review. Returned as
    /// free-form JSON (the underlying tool-call shape is already in
    /// the `OpenAPI` schema via `BusApprovalEnvelope`).
    #[schema(value_type = Object)]
    pub envelope: serde_json::Value,
}

#[cfg(feature = "bus")]
fn approval_to_view(a: &acteon_core::BusApproval) -> BusApprovalView {
    let envelope_kind = match &a.envelope {
        Some(acteon_core::BusApprovalEnvelope::ToolCall(_)) => "tool_call",
        None => "task_pause",
    }
    .to_string();
    BusApprovalView {
        approval_id: a.approval_id.clone(),
        namespace: a.namespace.clone(),
        tenant: a.tenant.clone(),
        kind: a.kind,
        conversation_id: a.conversation_id.clone(),
        task_id: a.task_id.clone(),
        correlation_token: a.correlation_token().to_string(),
        envelope_kind,
        status: a.status,
        reason: a.reason.clone(),
        created_at: a.created_at,
        expires_at: a.expires_at,
        decided_by: a.decided_by.clone(),
        decided_at: a.decided_at,
        decision_note: a.decision_note.clone(),
        produced_partition: a.produced_partition,
        produced_offset: a.produced_offset,
        produced_at: a.produced_at,
        delivery_error: a.delivery_error.clone(),
        envelope: a.envelope.as_ref().map_or(serde_json::Value::Null, |e| {
            serde_json::to_value(e).unwrap_or(serde_json::Value::Null)
        }),
    }
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct ListBusApprovalsParams {
    /// Filter by lifecycle status. Omit to list all.
    #[serde(default)]
    pub status: Option<acteon_core::BusApprovalStatus>,
    /// Filter by conversation id.
    #[serde(default)]
    pub conversation_id: Option<String>,
    /// Candidate page budget (1..=100; default 100).
    #[serde(default)]
    pub limit: Option<usize>,
    /// Opaque continuation cursor from the previous page.
    #[serde(default)]
    pub cursor: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ListBusApprovalsResponse {
    pub approvals: Vec<BusApprovalView>,
    pub count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub examined: usize,
    pub index_migration: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct BusApprovalDecisionRequest {
    /// Operator id making the decision. Persisted on the row for
    /// audit. Required: a decision without an actor would defeat
    /// HITL.
    pub decided_by: String,
    /// Free-form note attached to the decision. Capped at 4 KB.
    #[serde(default)]
    pub decision_note: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BusApprovalDecisionResponse {
    pub approval: BusApprovalView,
    /// Receipt from the resulting Kafka produce. Populated only on
    /// `approve`; `None` for `reject`.
    pub receipt: Option<ToolEnvelopeReceipt>,
}

/// **Phase 10**: write the pending-approvals index entry for an
/// approval row. The index lets listings filtered by
/// `status=pending` scan a smaller key space than the full approval
/// log.
#[cfg(feature = "bus")]
async fn write_pending_index(
    store: &std::sync::Arc<dyn acteon_state::StateStore>,
    namespace: &str,
    tenant: &str,
    approval_id: &str,
) -> Result<(), acteon_state::StateError> {
    let key = StateKey::new(
        namespace.to_string(),
        tenant.to_string(),
        KeyKind::PendingBusApprovals,
        approval_id,
    );
    store.set(&key, "", None).await
}

/// **Phase 10**: scan the pending-approvals index and dereference
/// each entry to its underlying approval row. Used by the list
/// endpoint when filtering for `status=pending` to avoid a full
/// scan of the approval log.
///
/// Index entries that point at rows that no longer exist (or have
/// transitioned out of Pending without clearing the index) are
/// silently skipped — the list endpoint applies the status filter
/// after this anyway.
#[cfg(feature = "bus")]
async fn scan_pending_index_rows_page(
    store: &std::sync::Arc<dyn acteon_state::StateStore>,
    namespace: &str,
    tenant: &str,
    after: Option<&str>,
    limit: usize,
) -> Result<acteon_state::BoundedStateScanPage, acteon_state::StateError> {
    let page = bus_bounded_page(
        store.as_ref(),
        Some(namespace),
        Some(tenant),
        KeyKind::PendingBusApprovals,
        None,
        after,
        limit,
    )
    .await?;
    let mut rows = Vec::with_capacity(page.entries.len());
    for (idx_key, _) in page.entries {
        let Some(approval_id) = idx_key.rsplit(':').next() else {
            continue;
        };
        let approval_key = StateKey::new(
            namespace.to_string(),
            tenant.to_string(),
            KeyKind::BusApproval,
            approval_id,
        );
        if let Some(raw) = store.get(&approval_key).await? {
            rows.push((idx_key, raw));
        } else {
            let stale_index_key = StateKey::new(
                namespace.to_string(),
                tenant.to_string(),
                KeyKind::PendingBusApprovals,
                approval_id,
            );
            let _ = store.delete(&stale_index_key).await;
        }
    }
    Ok(acteon_state::BoundedStateScanPage {
        entries: rows,
        next_cursor: page.next_cursor,
        examined: page.examined,
        backend_requests: page.backend_requests,
        index_migration: page.index_migration,
    })
}

/// Park a validated `ToolCall` envelope under a `BusApproval` row.
/// The eventual approve handler picks up the row, re-stamps the
/// envelope headers, and produces to Kafka.
#[cfg(feature = "bus")]
pub(super) async fn park_tool_call_for_approval(
    state: &AppState,
    namespace: &str,
    tenant: &str,
    conv: &acteon_core::Conversation,
    envelope: acteon_core::ToolCall,
    reason: Option<String>,
    ttl_ms: Option<u64>,
) -> axum::response::Response {
    let correlation_token = envelope.call_id.clone();
    let approval = match build_and_validate_tool_call_approval(
        namespace,
        tenant,
        &conv.conversation_id,
        envelope,
        reason,
        ttl_ms,
    ) {
        Ok(approval) => approval,
        Err(resp) => return resp,
    };
    if let Err(resp) = persist_parked_approval(state, &approval).await {
        return resp;
    }
    (
        StatusCode::ACCEPTED,
        Json(BusApprovalParkedReceipt {
            approval_id: approval.approval_id,
            namespace: approval.namespace,
            tenant: approval.tenant,
            conversation_id: conv.conversation_id.clone(),
            correlation_token,
            status: acteon_core::BusApprovalStatus::Pending,
            created_at: approval.created_at,
            expires_at: approval.expires_at,
        }),
    )
        .into_response()
}

#[cfg(feature = "bus")]
fn build_and_validate_tool_call_approval(
    namespace: &str,
    tenant: &str,
    conversation_id: &str,
    envelope: acteon_core::ToolCall,
    reason: Option<String>,
    ttl_ms: Option<u64>,
) -> Result<acteon_core::BusApproval, axum::response::Response> {
    let ttl_ms = ttl_ms.unwrap_or(acteon_core::DEFAULT_APPROVAL_TTL_MS);
    if let Err(e) = acteon_core::validate_approval_ttl(ttl_ms) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                error: e.to_string(),
            }),
        )
            .into_response());
    }
    let approval_id = uuid::Uuid::now_v7().to_string();
    let now = Utc::now();
    let expires_at =
        now + chrono::Duration::milliseconds(i64::try_from(ttl_ms).unwrap_or(i64::MAX));
    let approval = acteon_core::BusApproval {
        approval_id,
        namespace: namespace.to_string(),
        tenant: tenant.to_string(),
        kind: acteon_core::PauseKind::OperatorApproval,
        conversation_id: Some(conversation_id.to_string()),
        reason,
        envelope: Some(acteon_core::BusApprovalEnvelope::ToolCall(envelope)),
        task_id: None,
        task_resolution: None,
        authorization_requirement: None,
        authorization_resolution: None,
        status: acteon_core::BusApprovalStatus::Pending,
        created_at: now,
        expires_at,
        decided_by: None,
        decided_at: None,
        decision_note: None,
        produced_partition: None,
        produced_offset: None,
        produced_at: None,
        delivery_error: None,
        labels: HashMap::new(),
    };
    approval.validate().map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                error: e.to_string(),
            }),
        )
            .into_response()
    })?;
    Ok(approval)
}

#[cfg(feature = "bus")]
async fn persist_parked_approval(
    state: &AppState,
    approval: &acteon_core::BusApproval,
) -> Result<(), axum::response::Response> {
    let raw = serde_json::to_string(approval).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: e.to_string(),
            }),
        )
            .into_response()
    })?;
    let store: std::sync::Arc<dyn acteon_state::StateStore> =
        state.gateway.as_ref().state_store().clone();
    let key = StateKey::new(
        approval.namespace.clone(),
        approval.tenant.clone(),
        KeyKind::BusApproval,
        &approval.approval_id,
    );
    // `check_and_set` rather than `set` so a duplicate UUID (vanishingly
    // unlikely with v7 but the contract is "do not silently
    // overwrite") fails loudly instead of corrupting an existing
    // pending row.
    match store.check_and_set(&key, &raw, None).await {
        Ok(true) => {}
        Ok(false) => {
            return Err((
                StatusCode::CONFLICT,
                Json(ErrorResponse {
                    error: format!("approval id collision at {}", key.canonical()),
                }),
            )
                .into_response());
        }
        Err(e) => {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: e.to_string(),
                }),
            )
                .into_response());
        }
    }
    // Phase 10: write the pending-index entry so listings filtered
    // by `status=pending` can scan a smaller key space than the full
    // approval log. Index drift on best-effort write failure is
    // bounded — the operator can still fall back to a `status=`-less
    // list to find rows the index missed.
    if let Err(e) = write_pending_index(
        &store,
        &approval.namespace,
        &approval.tenant,
        &approval.approval_id,
    )
    .await
    {
        tracing::warn!(
            approval_id = %approval.approval_id,
            error = %e,
            "failed to write pending-approvals index entry; row exists but won't appear in pending-only listings",
        );
    }
    Ok(())
}

#[utoipa::path(
    get,
    path = "/v1/bus/approvals",
    tag = "bus",
    params(
        ListBusApprovalsParams,
    ),
    responses(
        (status = 200, description = "Approvals for the tenant", body = ListBusApprovalsResponse),
        (status = 503, description = "Bus feature disabled", body = ErrorResponse),
    ),
)]
pub async fn list_bus_approvals(
    State(state): State<AppState>,
    #[cfg(feature = "bus")] axum::Extension(identity): axum::Extension<CallerIdentity>,
    crate::auth::context::ScopedPath((namespace, tenant)): crate::auth::context::ScopedPath<(
        String,
        String,
    )>,
    Query(params): Query<ListBusApprovalsParams>,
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
        let store: std::sync::Arc<dyn acteon_state::StateStore> =
            state.gateway.as_ref().state_store().clone();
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
        let page_result = if params.status == Some(acteon_core::BusApprovalStatus::Pending) {
            scan_pending_index_rows_page(
                &store,
                &namespace,
                &tenant,
                params.cursor.as_deref(),
                limit,
            )
            .await
        } else {
            bus_bounded_page(
                store.as_ref(),
                Some(&namespace),
                Some(&tenant),
                KeyKind::BusApproval,
                None,
                params.cursor.as_deref(),
                limit,
            )
            .await
        };
        let page = match page_result {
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
        let can_manage =
            authorize_bus_op(&identity, &tenant, &namespace, BusOp::ManageConversation).is_ok();
        let approvals = filter_approval_views(
            &state,
            &identity,
            can_manage,
            (&namespace, &tenant),
            page.entries,
            &params,
        )
        .await;
        let count = approvals.len();
        (
            StatusCode::OK,
            Json(ListBusApprovalsResponse {
                approvals,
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
        let _ = (state, namespace, tenant, params);
        service_unavailable("bus feature not compiled")
    }
}

#[cfg(feature = "bus")]
async fn filter_approval_views(
    state: &AppState,
    identity: &CallerIdentity,
    can_manage: bool,
    scope: (&str, &str),
    entries: Vec<(String, String)>,
    params: &ListBusApprovalsParams,
) -> Vec<BusApprovalView> {
    let (namespace, tenant) = scope;
    let mut approvals = Vec::with_capacity(entries.len());
    let mut conv_acl_cache: HashMap<String, bool> = HashMap::new();
    for (_k, raw) in entries {
        let Ok(a) = serde_json::from_str::<acteon_core::BusApproval>(&raw) else {
            continue;
        };
        if let Some(s) = params.status
            && a.status != s
        {
            continue;
        }
        if let Some(c) = params.conversation_id.as_deref()
            && a.conversation_id.as_deref() != Some(c)
        {
            continue;
        }
        if !can_manage && let Some(ref conv_id) = a.conversation_id {
            let allowed = if let Some(&cached) = conv_acl_cache.get(conv_id) {
                cached
            } else {
                let ok = match load_conversation(state, namespace, tenant, conv_id).await {
                    Ok(conv) => enforce_conversation_read_acl(identity, &conv).is_ok(),
                    Err(_) => false,
                };
                conv_acl_cache.insert(conv_id.clone(), ok);
                ok
            };
            if !allowed {
                continue;
            }
        }
        approvals.push(approval_to_view(&a));
    }
    approvals
}

#[utoipa::path(
    get,
    path = "/v1/bus/approvals/{approval_id}",
    tag = "bus",
    params(
        ("approval_id" = String, Path),
    ),
    responses(
        (status = 200, description = "Approval", body = BusApprovalView),
        (status = 404, description = "Approval not found", body = ErrorResponse),
        (status = 503, description = "Bus feature disabled", body = ErrorResponse),
    ),
)]
pub async fn get_bus_approval(
    State(state): State<AppState>,
    #[cfg(feature = "bus")] axum::Extension(identity): axum::Extension<CallerIdentity>,
    crate::auth::context::ScopedPath((namespace, tenant, approval_id)): crate::auth::context::ScopedPath<(String, String, String)>,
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
        let approval = match load_approval(&state, &namespace, &tenant, &approval_id).await {
            Ok(a) => a,
            Err(resp) => return resp,
        };
        if authorize_bus_op(&identity, &tenant, &namespace, BusOp::ManageConversation).is_err()
            && let Some(ref conv_id) = approval.conversation_id
        {
            let Ok(conv) = load_conversation(&state, &namespace, &tenant, conv_id).await else {
                return (
                    StatusCode::FORBIDDEN,
                    Json(ErrorResponse {
                        error: format!(
                            "cannot verify conversation ACL for approval '{approval_id}'"
                        ),
                    }),
                )
                    .into_response();
            };
            if let Err(resp) = enforce_conversation_read_acl(&identity, &conv) {
                return resp;
            }
        }
        (StatusCode::OK, Json(approval_to_view(&approval))).into_response()
    }
    #[cfg(not(feature = "bus"))]
    {
        let _ = (state, namespace, tenant, approval_id);
        service_unavailable("bus feature not compiled")
    }
}

#[cfg(feature = "bus")]
async fn load_approval(
    state: &AppState,
    namespace: &str,
    tenant: &str,
    approval_id: &str,
) -> Result<acteon_core::BusApproval, axum::response::Response> {
    if let Err(e) = acteon_core::validate_approval_id(approval_id) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                error: e.to_string(),
            }),
        )
            .into_response());
    }
    let key = StateKey::new(
        namespace.to_string(),
        tenant.to_string(),
        KeyKind::BusApproval,
        approval_id,
    );
    let store: std::sync::Arc<dyn acteon_state::StateStore> = {
        let gw = state.gateway.as_ref();
        gw.state_store().clone()
    };
    match store.get(&key).await {
        Ok(Some(raw)) => serde_json::from_str(&raw).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: format!("corrupt approval record at {}: {e}", key.canonical()),
                }),
            )
                .into_response()
        }),
        Ok(None) => Err((
            StatusCode::NOT_FOUND,
            Json(ErrorResponse {
                error: format!("approval {namespace}.{tenant}.{approval_id} not found"),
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
    path = "/v1/bus/approvals/{approval_id}/approve",
    tag = "bus",
    request_body = BusApprovalDecisionRequest,
    params(
        ("approval_id" = String, Path),
    ),
    responses(
        (status = 200, description = "Approved and produced", body = BusApprovalDecisionResponse),
        (status = 202, description = "Published; durable finalization uncertain", body = BusApprovalDecisionResponse),
        (status = 400, description = "Invalid decision body", body = ErrorResponse),
        (status = 404, description = "Approval not found", body = ErrorResponse),
        (status = 409, description = "Approval already decided", body = ErrorResponse),
        (status = 503, description = "Bus feature disabled", body = ErrorResponse),
    ),
)]
pub async fn approve_bus_approval(
    State(state): State<AppState>,
    #[cfg(feature = "bus")] axum::Extension(identity): axum::Extension<CallerIdentity>,
    crate::auth::context::ScopedPath((namespace, tenant, approval_id)): crate::auth::context::ScopedPath<(String, String, String)>,
    Json(req): Json<BusApprovalDecisionRequest>,
) -> impl IntoResponse {
    #[cfg(feature = "bus")]
    {
        let Some(backend) = state.bus_backend.clone() else {
            return service_unavailable("bus feature not enabled");
        };
        if let Err(resp) =
            authorize_bus_op(&identity, &tenant, &namespace, BusOp::ManageConversation)
        {
            return resp;
        }
        if let Err(resp) = authorize_bus_op(&identity, &tenant, &namespace, BusOp::Publish) {
            return resp;
        }
        if let Err(resp) = validate_decision_note(req.decision_note.as_deref()) {
            return resp;
        }
        let store = state.gateway.state_store().clone();
        let approvals = crate::bus_delivery::ApprovalOperations::new(store, backend);
        let claim = match approvals
            .claim_for_delivery(
                &namespace,
                &tenant,
                &approval_id,
                &req.decided_by,
                req.decision_note.as_deref(),
                Utc::now(),
            )
            .await
        {
            Ok(claim) => claim,
            Err(error) => return approval_decision_error_response(&error),
        };
        if !claim.newly_claimed {
            tracing::info!(approval_id = %claim.approval.approval_id,
                "approve called on Approving row; treating as retry");
        }
        match approvals
            .deliver(&namespace, &tenant, &approval_id, true)
            .await
        {
            Ok(delivery) => bus_approval_delivery_response(delivery),
            Err(error) => approval_delivery_error_response(error),
        }
    }
    #[cfg(not(feature = "bus"))]
    {
        let _ = (state, namespace, tenant, approval_id, req);
        service_unavailable("bus feature not compiled")
    }
}

#[cfg(feature = "bus")]
fn approval_delivery_error_response(
    error: crate::bus_delivery::ApprovalDeliveryError,
) -> axum::response::Response {
    if let crate::bus_delivery::ApprovalDeliveryError::Validation(validation) = error {
        return delivery_validation_response(validation);
    }
    let status = match &error {
        crate::bus_delivery::ApprovalDeliveryError::Conflict => StatusCode::CONFLICT,
        crate::bus_delivery::ApprovalDeliveryError::Transport(_) => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (
        status,
        Json(ErrorResponse {
            error: error.to_string(),
        }),
    )
        .into_response()
}

#[cfg(feature = "bus")]
fn bus_approval_delivery_response(
    delivery: crate::bus_delivery::ApprovalDelivery,
) -> axum::response::Response {
    let approval_view = approval_to_view(&delivery.approval);
    let receipt = delivery.receipt;
    let mut cursor_map = std::collections::BTreeMap::new();
    cursor_map.insert(receipt.partition, receipt.offset);
    let cursor = encode_replay_cursor(&cursor_map);
    let status = if delivery.finalized {
        StatusCode::OK
    } else {
        StatusCode::ACCEPTED
    };
    (
        status,
        Json(BusApprovalDecisionResponse {
            approval: approval_view,
            receipt: Some(ToolEnvelopeReceipt {
                events_topic: receipt.topic,
                conversation_id: delivery.conversation_id,
                call_id: delivery.call_id,
                partition: receipt.partition,
                offset: receipt.offset,
                produced_at: receipt.timestamp,
                cursor,
            }),
        }),
    )
        .into_response()
}

#[utoipa::path(
    post,
    path = "/v1/bus/approvals/{approval_id}/reject",
    tag = "bus",
    request_body = BusApprovalDecisionRequest,
    params(
        ("approval_id" = String, Path),
    ),
    responses(
        (status = 200, description = "Rejected", body = BusApprovalDecisionResponse),
        (status = 400, description = "Invalid decision body", body = ErrorResponse),
        (status = 404, description = "Approval not found", body = ErrorResponse),
        (status = 409, description = "Approval already decided", body = ErrorResponse),
        (status = 503, description = "Bus feature disabled", body = ErrorResponse),
    ),
)]
pub async fn reject_bus_approval(
    State(state): State<AppState>,
    #[cfg(feature = "bus")] axum::Extension(identity): axum::Extension<CallerIdentity>,
    crate::auth::context::ScopedPath((namespace, tenant, approval_id)): crate::auth::context::ScopedPath<(String, String, String)>,
    Json(req): Json<BusApprovalDecisionRequest>,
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
        if let Err(resp) = validate_decision_note(req.decision_note.as_deref()) {
            return resp;
        }
        let approvals = crate::bus_delivery::ApprovalOperations::new(
            state.gateway.state_store().clone(),
            state.bus_backend.clone().expect("checked above"),
        );
        let updated = approvals
            .reject(
                &namespace,
                &tenant,
                &approval_id,
                &req.decided_by,
                req.decision_note.as_deref(),
                Utc::now(),
            )
            .await;
        match updated {
            Ok(approval) => (
                StatusCode::OK,
                Json(BusApprovalDecisionResponse {
                    approval: approval_to_view(&approval),
                    receipt: None,
                }),
            )
                .into_response(),
            Err(error) => approval_decision_error_response(&error),
        }
    }
    #[cfg(not(feature = "bus"))]
    {
        let _ = (state, namespace, tenant, approval_id, req);
        service_unavailable("bus feature not compiled")
    }
}

#[cfg(feature = "bus")]
fn validate_decision_note(note: Option<&str>) -> Result<(), axum::response::Response> {
    if let Some(n) = note
        && n.len() > acteon_core::MAX_APPROVAL_NOTE_BYTES
    {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                error: format!(
                    "decision_note exceeds {} bytes",
                    acteon_core::MAX_APPROVAL_NOTE_BYTES
                ),
            }),
        )
            .into_response());
    }
    Ok(())
}
