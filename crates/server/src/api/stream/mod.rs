//! SSE event streaming endpoint.
//!
//! Provides a `GET /v1/stream` endpoint that lets authenticated clients
//! subscribe to real-time action outcomes via Server-Sent Events (SSE).
//!
//! ## Security controls
//!
//! - **Authentication**: requires valid Bearer token or API key (via `AuthLayer`)
//! - **Tenant isolation**: events are filtered server-side based on caller grants
//! - **Connection limits**: per-tenant concurrent SSE connection cap (default: 10)
//! - **Backpressure**: slow clients that fall behind receive a lagged warning
//!   and the stream continues from the latest event
//!
//! ## Reconnection with catch-up
//!
//! Stream event IDs are `UUIDv7` values with embedded millisecond timestamps.
//! When a client reconnects with the `Last-Event-ID` header, the server queries
//! the audit store for events that occurred after the given ID's timestamp
//! and replays them before switching to the live broadcast stream.

use crate::auth::context::ScopedQuery;
use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use chrono::Utc;
use futures::stream::Stream;
use serde::Deserialize;
use tokio::sync::broadcast;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::BroadcastStream;
use tracing::{debug, warn};

use acteon_audit::AuditQuery;
use acteon_audit::store::AuditStore;
use acteon_core::stream::{
    outcome_category, reconstruct_outcome, sanitize_outcome, timestamp_from_event_id,
};
use acteon_core::{StreamEvent, StreamEventType};

use crate::auth::identity::CallerIdentity;
use crate::auth::role::Permission;

use super::AppState;

/// Maximum age of the `Last-Event-ID` timestamp for catch-up replay.
const MAX_REPLAY_WINDOW: Duration = Duration::from_secs(300);

/// Maximum number of audit records to fetch for catch-up replay.
const MAX_REPLAY_EVENTS: u32 = 1000;

/// Global registry tracking active SSE connections per tenant.
///
/// Uses a simple `HashMap<String, AtomicUsize>` behind a `tokio::sync::RwLock`.
/// The `AtomicUsize` approach avoids holding the write lock during the
/// entire SSE session -- we only take a write lock to insert a new tenant entry.
pub struct ConnectionRegistry {
    connections: tokio::sync::RwLock<HashMap<String, Arc<AtomicUsize>>>,
    max_per_tenant: usize,
}

impl ConnectionRegistry {
    /// Create a new connection registry with the given per-tenant limit.
    pub fn new(max_per_tenant: usize) -> Self {
        Self {
            connections: tokio::sync::RwLock::new(HashMap::new()),
            max_per_tenant,
        }
    }

    /// Try to acquire a connection slot for the given tenant.
    /// Returns `Some(guard)` on success, `None` if the limit is reached.
    pub async fn try_acquire(&self, tenant: &str) -> Option<ConnectionGuard> {
        // Fast path: read lock to check existing counter.
        {
            let conns = self.connections.read().await;
            if let Some(counter) = conns.get(tenant) {
                return self.reserve(counter);
            }
        }
        // Slow path: write lock to insert new tenant entry.
        let mut conns = self.connections.write().await;
        let counter = conns
            .entry(tenant.to_owned())
            .or_insert_with(|| Arc::new(AtomicUsize::new(0)));
        self.reserve(counter)
    }

    fn reserve(&self, counter: &Arc<AtomicUsize>) -> Option<ConnectionGuard> {
        // Admission is one atomic operation, including on the shared-lock
        // fast path. A load followed by fetch_add can overbook the tenant.
        let mut current = counter.load(Ordering::Relaxed);
        loop {
            if current >= self.max_per_tenant {
                return None;
            }
            match counter.compare_exchange_weak(
                current,
                current + 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(observed) => current = observed,
            }
        }
        Some(ConnectionGuard {
            counter: Arc::clone(counter),
        })
    }
}

/// RAII guard that decrements the connection counter on drop.
pub struct ConnectionGuard {
    counter: Arc<AtomicUsize>,
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Query parameters for the SSE stream endpoint.
#[derive(Debug, Deserialize, Default, Clone)]
pub struct StreamQuery {
    /// Filter events by namespace.
    pub namespace: Option<String>,
    /// Filter events by action type.
    pub action_type: Option<String>,
    /// Filter events by outcome category (e.g., `executed`, `suppressed`, `failed`).
    pub outcome: Option<String>,
    /// Filter events by stream event type (e.g., `action_dispatched`, `group_flushed`).
    pub event_type: Option<String>,
    /// Filter events by chain ID (matches `ChainAdvanced`, `ChainStepCompleted`,
    /// `ChainCompleted` events for this chain).
    pub chain_id: Option<String>,
    /// Filter events by group ID (matches `GroupFlushed`, `GroupEventAdded`,
    /// `GroupResolved` events for this group).
    pub group_id: Option<String>,
    /// Filter events by action ID (matches events where
    /// `StreamEvent.action_id` equals this value).
    pub action_id: Option<String>,
}

/// `GET /v1/stream` -- subscribe to real-time action outcomes via SSE.
///
/// The stream emits events as they flow through the gateway pipeline.
/// Events are filtered server-side based on the caller's tenant grants
/// and optional query-parameter filters.
///
/// On reconnection, the `Last-Event-ID` header is used to replay missed
/// events from the audit store before switching to the live broadcast.
pub async fn stream(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    headers: HeaderMap,
    ScopedQuery(query): ScopedQuery<StreamQuery>,
) -> Result<impl IntoResponse, (StatusCode, axum::Json<serde_json::Value>)> {
    // 1. Check role permission.
    if !identity.role.has_permission(Permission::StreamSubscribe) {
        return Err((
            StatusCode::FORBIDDEN,
            axum::Json(serde_json::json!({
                "error": "insufficient permissions: stream subscribe requires at least viewer role"
            })),
        ));
    }

    // 2. Determine the caller's allowed tenants for filtering.
    let allowed_tenants: Option<Vec<String>> = identity
        .allowed_tenants()
        .map(|tenants| tenants.into_iter().map(String::from).collect());

    // 3. Enforce per-tenant connection limit.
    //    For wildcard callers, use the caller ID as the bucket.
    let connection_bucket = match &allowed_tenants {
        Some(tenants) if tenants.len() == 1 => tenants[0].clone(),
        _ => format!("caller:{}", identity.id),
    };

    let conn_registry = state.connection_registry.as_ref().ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            axum::Json(serde_json::json!({
                "error": "SSE streaming is not enabled"
            })),
        )
    })?;

    let guard = conn_registry
        .try_acquire(&connection_bucket)
        .await
        .ok_or_else(|| {
            (
                StatusCode::TOO_MANY_REQUESTS,
                axum::Json(serde_json::json!({
                    "error": "too many concurrent SSE connections for this tenant"
                })),
            )
        })?;

    // 4. Subscribe to the broadcast channel BEFORE querying audit (avoids gap).
    let gateway = state.gateway.as_ref();
    let rx = gateway.stream_tx().subscribe();

    // 5. Attempt catch-up replay from audit store if Last-Event-ID is present.
    let last_event_id = headers
        .get("Last-Event-ID")
        .or_else(|| headers.get("last-event-id"))
        .and_then(|v| v.to_str().ok())
        .map(String::from);

    let (replay_events, last_replayed_id) = if let Some(ref id) = last_event_id {
        replay_from_audit(
            state.audit.as_deref(),
            id,
            Some(&identity),
            allowed_tenants.as_ref(),
            &query,
        )
        .await
    } else {
        (Vec::new(), None)
    };

    // 6. Build the filtered SSE stream (replay + live).
    let event_stream = make_event_stream_inner(
        rx,
        Some(identity),
        allowed_tenants,
        query,
        guard,
        last_replayed_id,
    );

    // Prepend replay events before the live stream.
    let replay_stream = futures::stream::iter(replay_events);
    let combined = replay_stream.chain(event_stream);

    Ok(Sse::new(combined).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("ping"),
    ))
}

/// Replay missed events from the audit store for `Last-Event-ID` catch-up.
///
/// Returns the replayed SSE events (in chronological order) and the cutoff
/// timestamp used for deduplicating against the live broadcast stream.
async fn replay_from_audit(
    audit: Option<&dyn AuditStore>,
    last_event_id: &str,
    identity: Option<&CallerIdentity>,
    allowed_tenants: Option<&Vec<String>>,
    query: &StreamQuery,
) -> (Vec<Result<Event, Infallible>>, Option<String>) {
    let Some(audit) = audit else {
        debug!("no audit store configured, skipping SSE replay");
        return (Vec::new(), None);
    };

    let Some(event_ts) = timestamp_from_event_id(last_event_id) else {
        warn!(
            last_event_id,
            "Last-Event-ID is not a valid `UUIDv7`, skipping replay"
        );
        return (Vec::new(), None);
    };

    // Clamp to max replay window.
    let now = Utc::now();
    let max_replay_window = chrono::Duration::from_std(MAX_REPLAY_WINDOW).unwrap_or_default();
    let earliest_allowed = now - max_replay_window;
    let from = if event_ts < earliest_allowed {
        debug!(
            clamped_from = %earliest_allowed,
            original = %event_ts,
            "Last-Event-ID timestamp older than max replay window, clamping"
        );
        earliest_allowed
    } else {
        event_ts
    };

    // Build audit query with same filters as the stream query. Pin `tenant`
    // when the caller is single-tenant scoped so busy peer tenants cannot
    // crowd out this caller's catch-up events within `MAX_REPLAY_EVENTS`.
    let scoped_tenant = allowed_tenants.and_then(|t| (t.len() == 1).then(|| t[0].clone()));
    let audit_query = AuditQuery {
        from: Some(from),
        namespace: query.namespace.clone(),
        tenant: scoped_tenant,
        action_type: query.action_type.clone(),
        outcome: query.outcome.clone(),
        limit: Some(MAX_REPLAY_EVENTS),
        ..AuditQuery::default()
    };

    let page = match audit.query(&audit_query).await {
        Ok(page) => page,
        Err(e) => {
            warn!(error = %e, "audit query failed during SSE replay, skipping");
            return (Vec::new(), None);
        }
    };

    // Audit store returns descending order; reverse for chronological replay.
    let mut records = page.records;
    records.reverse();

    let mut replay_events = Vec::new();
    let mut last_id = Some(last_event_id.to_string());

    for record in &records {
        // Skip the event that the client already has.
        if record.id == last_event_id {
            continue;
        }

        // Enforce full caller grant authorization (tenant, namespace,
        // provider, action_type) when caller identity is available, falling
        // back to allowed_tenants when invoked from unit tests without one.
        if let Some(id) = identity {
            if !id.is_authorized(
                &record.tenant,
                &record.namespace,
                &record.provider,
                &record.action_type,
            ) {
                continue;
            }
        } else if let Some(tenants) = allowed_tenants
            && !tenants.iter().any(|t| t == &record.tenant)
        {
            continue;
        }

        // Reconstruct the outcome (only for action_dispatched events).
        let outcome = match reconstruct_outcome(&record.outcome, &record.outcome_details) {
            Some(o) => sanitize_outcome(&o),
            None => continue,
        };

        let stream_event = StreamEvent {
            id: record.id.clone(),
            timestamp: record.dispatched_at,
            event_type: StreamEventType::ActionDispatched {
                outcome,
                provider: record.provider.clone(),
            },
            namespace: record.namespace.clone(),
            tenant: record.tenant.clone(),
            action_type: Some(record.action_type.clone()),
            action_id: Some(record.action_id.clone()),
        };

        // Track the latest replayed event ID for dedup cutoff.
        last_id = Some(stream_event.id.clone());

        let event_id = stream_event.id.clone();
        let type_tag = stream_event_type_tag(&stream_event.event_type);
        if let Ok(json) = serde_json::to_string(&stream_event) {
            replay_events.push(Ok(Event::default().id(event_id).event(type_tag).data(json)));
        }
    }

    debug!(
        replayed = replay_events.len(),
        last_id = ?last_id,
        "SSE replay complete"
    );

    (replay_events, last_id)
}

/// Build a filtered SSE event stream from the broadcast receiver.
///
/// The `conn_guard` is moved into the stream future so it is dropped when
/// the client disconnects, releasing the connection slot.
///
/// When `live_cutoff` is set, broadcast events with timestamps at or before
/// the cutoff are skipped to prevent duplicate delivery of replayed events.
pub fn make_event_stream(
    rx: broadcast::Receiver<StreamEvent>,
    allowed_tenants: Option<Vec<String>>,
    query: StreamQuery,
    conn_guard: ConnectionGuard,
    last_replayed_id: Option<String>,
) -> impl Stream<Item = Result<Event, Infallible>> {
    make_event_stream_inner(
        rx,
        None,
        allowed_tenants,
        query,
        conn_guard,
        last_replayed_id,
    )
}

fn event_authorized_for_identity(identity: &CallerIdentity, event: &StreamEvent) -> bool {
    if !identity.can_manage_scope(&event.tenant, &event.namespace) {
        return false;
    }
    if let StreamEventType::ActionDispatched { ref provider, .. } = event.event_type {
        let action_type = event.action_type.as_deref().unwrap_or("*");
        return identity.is_authorized(&event.tenant, &event.namespace, provider, action_type);
    }
    true
}

fn make_event_stream_inner(
    rx: broadcast::Receiver<StreamEvent>,
    identity: Option<CallerIdentity>,
    allowed_tenants: Option<Vec<String>>,
    query: StreamQuery,
    conn_guard: ConnectionGuard,
    last_replayed_id: Option<String>,
) -> impl Stream<Item = Result<Event, Infallible>> {
    let broadcast_stream = BroadcastStream::new(rx);

    // Move conn_guard into the closure so it is dropped when the stream ends
    // (i.e., when the client disconnects). This releases the connection slot.
    broadcast_stream.filter_map(move |result| {
        let _ = &conn_guard;
        match result {
            Ok(event) => {
                // Dedup: skip events already covered by replay.
                // Since event IDs are UUIDv7, they are lexicographically sortable by time.
                if let Some(ref last_id) = last_replayed_id
                    && &event.id <= last_id
                {
                    return None;
                }

                // Tenant & grant isolation: skip events the caller is not authorized to see.
                if let Some(ref id) = identity
                    && !event_authorized_for_identity(id, &event)
                {
                    return None;
                }
                if let Some(ref tenants) = allowed_tenants
                    && !tenants.iter().any(|t| t == &event.tenant)
                {
                    return None;
                }

                // Apply optional query filters.
                if let Some(ref ns) = query.namespace
                    && &event.namespace != ns
                {
                    return None;
                }
                if let Some(ref at) = query.action_type
                    && event.action_type.as_deref() != Some(at.as_str())
                {
                    return None;
                }
                if let Some(ref et) = query.event_type {
                    let type_tag = stream_event_type_tag(&event.event_type);
                    if type_tag != et {
                        return None;
                    }
                }
                if let Some(ref oc) = query.outcome {
                    if let StreamEventType::ActionDispatched { ref outcome, .. } = event.event_type
                    {
                        if outcome_category(outcome) != oc.as_str() {
                            return None;
                        }
                    } else {
                        // Non-dispatch events don't have an outcome category.
                        return None;
                    }
                }
                if let Some(ref cid) = query.chain_id
                    && !event_matches_chain_id(&event.event_type, cid)
                {
                    return None;
                }
                if let Some(ref gid) = query.group_id
                    && !event_matches_group_id(&event.event_type, gid)
                {
                    return None;
                }
                if let Some(ref aid) = query.action_id
                    && event.action_id.as_deref() != Some(aid.as_str())
                {
                    return None;
                }

                // Serialize and emit.
                let event_id = event.id.clone();
                let type_tag = stream_event_type_tag(&event.event_type);
                match serde_json::to_string(&event) {
                    Ok(json) => Some(Ok(Event::default().id(event_id).event(type_tag).data(json))),
                    Err(e) => {
                        warn!(error = %e, "failed to serialize stream event");
                        None
                    }
                }
            }
            Err(tokio_stream::wrappers::errors::BroadcastStreamRecvError::Lagged(n)) => {
                debug!(skipped = n, "SSE client lagged, skipping events");
                // Emit a warning event so the client knows events were dropped.
                Some(Ok(Event::default()
                    .event("lagged")
                    .data(format!("{{\"skipped\":{n}}}"))))
            }
        }
    })
}

/// Check if a stream event's chain ID matches the given chain ID.
fn event_matches_chain_id(event_type: &StreamEventType, chain_id: &str) -> bool {
    match event_type {
        StreamEventType::ChainAdvanced { chain_id: cid }
        | StreamEventType::ChainStepCompleted { chain_id: cid, .. }
        | StreamEventType::ChainCompleted { chain_id: cid, .. } => cid == chain_id,
        _ => false,
    }
}

/// Check if a stream event's group ID matches the given group ID.
fn event_matches_group_id(event_type: &StreamEventType, group_id: &str) -> bool {
    match event_type {
        StreamEventType::GroupFlushed { group_id: gid, .. }
        | StreamEventType::GroupEventAdded { group_id: gid, .. }
        | StreamEventType::GroupResolved { group_id: gid, .. } => gid == group_id,
        _ => false,
    }
}

/// Return the SSE event type tag for a [`StreamEventType`].
pub(crate) fn stream_event_type_tag(event_type: &StreamEventType) -> &'static str {
    match event_type {
        StreamEventType::ActionDispatched { .. } => "action_dispatched",
        StreamEventType::GroupFlushed { .. } => "group_flushed",
        StreamEventType::Timeout { .. } => "timeout",
        StreamEventType::ChainAdvanced { .. } => "chain_advanced",
        StreamEventType::ApprovalRequired { .. } => "approval_required",
        StreamEventType::ScheduledActionDue { .. } => "scheduled_action_due",
        StreamEventType::ChainStepCompleted { .. } => "chain_step_completed",
        StreamEventType::ChainCompleted { .. } => "chain_completed",
        StreamEventType::GroupEventAdded { .. } => "group_event_added",
        StreamEventType::GroupResolved { .. } => "group_resolved",
        StreamEventType::ApprovalResolved { .. } => "approval_resolved",
        StreamEventType::ActionStatusChanged { .. } => "action_status_changed",
        StreamEventType::TaskTransitioned { .. } => "task_transitioned",
        StreamEventType::TaskHistoryAppended { .. } => "task_history_appended",
        StreamEventType::TaskArtifactUpdated { .. } => "task_artifact_updated",
        StreamEventType::Unknown => "unknown",
    }
}

#[cfg(test)]
mod tests;
