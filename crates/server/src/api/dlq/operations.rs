use super::{
    DlqAcknowledgeRequest, DlqClaimRequest, DlqClaimResponse, DlqDiscardRequest, DlqPageResponse,
    DlqRecord, DlqResolution, DlqResolveRequest, DlqTokenRequest, ListDlqParams, Reply, error,
    models, owner, read_sink, recovery_error, recovery_sink, selection,
};
use crate::api::{
    AppState,
    dispatch::{self, DispatchInput, DispatchObserver, DispatchQuery},
    schemas::ErrorResponse,
};
use crate::{
    auth::{identity::CallerIdentity, projection::AuthenticatedExecutionConfiguration},
    error::ServerError,
};
use acteon_executor::dlq::recovery::{
    DeadLetterClaim, DeadLetterCommand, DeadLetterRecord, DeadLetterStatus,
};
use acteon_executor::{DeadLetterSelection, DeadLetterSink};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use std::sync::Arc;

fn record_reply(record: DeadLetterRecord) -> Reply {
    (
        StatusCode::OK,
        Json(serde_json::json!(DlqRecord::from_record(record, true))),
    )
}
fn token(identity: &CallerIdentity, token: String) -> DeadLetterClaim {
    DeadLetterClaim {
        token,
        owner: owner(identity),
    }
}

#[utoipa::path(get, path="/v1/dlq/entries", tag="DLQ", summary="List retained dead-letter metadata", params(ListDlqParams), responses((status=200, body=DlqPageResponse), (status=503, body=ErrorResponse)))]
pub async fn list_entries(
    State(state): State<AppState>,
    Extension(identity): Extension<CallerIdentity>,
    Query(params): Query<ListDlqParams>,
) -> Response {
    if params
        .cursor
        .as_ref()
        .is_some_and(|cursor| cursor.len() > 16_384)
    {
        return error(StatusCode::BAD_REQUEST, "DLQ cursor is too long").into_response();
    }
    let sink = match read_sink(&state) {
        Ok(sink) => sink,
        Err(response) => return response.into_response(),
    };
    match sink
        .page(
            &selection(&identity),
            params.cursor.as_deref(),
            params.limit,
        )
        .await
    {
        Ok(page) => Json(DlqPageResponse {
            entries: page
                .entries
                .into_iter()
                .filter(|record| params.include_resolved || !record.resolved())
                .map(|record| DlqRecord::from_record(record, false))
                .collect(),
            next_cursor: page.next_cursor,
            examined: page.examined,
        })
        .into_response(),
        Err(err) => recovery_error(err).into_response(),
    }
}

#[utoipa::path(get, path="/v1/dlq/entries/{id}", tag="DLQ", summary="Inspect a retained dead letter", params(("id"=String, Path)), responses((status=200, body=DlqRecord), (status=404, body=ErrorResponse)))]
pub async fn get_entry(
    State(state): State<AppState>,
    Extension(identity): Extension<CallerIdentity>,
    Path(id): Path<String>,
) -> Response {
    let sink = match recovery_sink(&state, &identity) {
        Ok(sink) => sink,
        Err(response) => return response.into_response(),
    };
    match sink.inspect(&selection(&identity), &id).await {
        Ok(Some(record)) => record_reply(record).into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, "dead-letter entry not found").into_response(),
        Err(err) => recovery_error(err).into_response(),
    }
}

#[utoipa::path(post, path="/v1/dlq/entries/{id}/claim", tag="DLQ", summary="Claim a dead letter", description="Retry the same request_id to recover a lost response before the lease expires. Ownership is bound to the authenticated caller; the claim token is never listed.", params(("id"=String, Path)), request_body=DlqClaimRequest, responses((status=200, body=DlqClaimResponse), (status=409, body=ErrorResponse)))]
pub async fn claim_entry(
    State(state): State<AppState>,
    Extension(identity): Extension<CallerIdentity>,
    Path(id): Path<String>,
    Json(request): Json<DlqClaimRequest>,
) -> Response {
    let sink = match recovery_sink(&state, &identity) {
        Ok(sink) => sink,
        Err(response) => return response.into_response(),
    };
    let command = DeadLetterCommand::Claim {
        request_id: request.request_id,
        owner: owner(&identity),
        lease_seconds: request.lease_seconds,
    };
    match sink.transition(&selection(&identity), &id, &command).await {
        Ok(result) => {
            let DeadLetterStatus::Claimed {
                ref claim,
                expires_at,
                ..
            } = result.record.status
            else {
                return error(StatusCode::CONFLICT, "entry is not claimable").into_response();
            };
            let claim_token = claim.token.clone();
            Json(DlqClaimResponse {
                entry: DlqRecord::from_record(result.record, true),
                claim_token,
                expires_at: models::timestamp(expires_at),
            })
            .into_response()
        }
        Err(err) => recovery_error(err).into_response(),
    }
}

#[utoipa::path(post, path="/v1/dlq/entries/{id}/acknowledge", tag="DLQ", summary="Acknowledge a claimed dead letter", description="Records resolution evidence and retains the original failure and receipt for recovery. Requires the caller's current claim token.", params(("id"=String, Path)), request_body=DlqAcknowledgeRequest, responses((status=200, body=DlqRecord), (status=409, body=ErrorResponse)))]
pub async fn acknowledge_entry(
    State(state): State<AppState>,
    Extension(identity): Extension<CallerIdentity>,
    Path(id): Path<String>,
    Json(request): Json<DlqAcknowledgeRequest>,
) -> Response {
    mutate(
        &state,
        &identity,
        &id,
        DeadLetterCommand::Acknowledge {
            claim: token(&identity, request.claim_token),
            receipt: request.receipt,
        },
    )
    .await
}

#[utoipa::path(post, path="/v1/dlq/entries/{id}/discard", tag="DLQ", summary="Explicitly discard a claimed dead letter", description="Records an explicit discard reason. The retained receipt and payload remain inspectable during receipt retention.", params(("id"=String, Path)), request_body=DlqDiscardRequest, responses((status=200, body=DlqRecord), (status=409, body=ErrorResponse)))]
pub async fn discard_entry(
    State(state): State<AppState>,
    Extension(identity): Extension<CallerIdentity>,
    Path(id): Path<String>,
    Json(request): Json<DlqDiscardRequest>,
) -> Response {
    mutate(
        &state,
        &identity,
        &id,
        DeadLetterCommand::Discard {
            claim: token(&identity, request.claim_token),
            reason: request.reason,
        },
    )
    .await
}

async fn mutate(
    state: &AppState,
    identity: &CallerIdentity,
    id: &str,
    command: DeadLetterCommand,
) -> Response {
    let sink = match recovery_sink(state, identity) {
        Ok(sink) => sink,
        Err(response) => return response.into_response(),
    };
    match sink.transition(&selection(identity), id, &command).await {
        Ok(result) => record_reply(result.record).into_response(),
        Err(err) => recovery_error(err).into_response(),
    }
}

#[utoipa::path(post, path="/v1/dlq/entries/{id}/resolve", tag="DLQ", summary="Reconcile an abandoned or recorded replay", description="An operator supplies evidence after checking the provider outcome. The attempt_id fences reconciliation against a different attempt. Records the resolver independently of the original claimant and never invokes a provider.", params(("id"=String, Path)), request_body=DlqResolveRequest, responses((status=200, body=DlqRecord), (status=409, body=ErrorResponse)))]
pub async fn resolve_entry(
    State(state): State<AppState>,
    Extension(identity): Extension<CallerIdentity>,
    Path(id): Path<String>,
    Json(request): Json<DlqResolveRequest>,
) -> Response {
    let sink = match recovery_sink(&state, &identity) {
        Ok(sink) => sink,
        Err(response) => return response.into_response(),
    };
    let record = match sink.inspect(&selection(&identity), &id).await {
        Ok(Some(record)) => record,
        Ok(None) => {
            return error(StatusCode::NOT_FOUND, "dead-letter entry not found").into_response();
        }
        Err(err) => return recovery_error(err).into_response(),
    };
    let Some(claim) =
        models::claim(&record).filter(|claim| models::attempt_id(claim) == request.attempt_id)
    else {
        return error(
            StatusCode::CONFLICT,
            "replay attempt changed; inspect it before resolving",
        )
        .into_response();
    };
    mutate(
        &state,
        &identity,
        &id,
        DeadLetterCommand::Reconcile {
            expected_claim: claim.clone(),
            resolved_by: owner(&identity),
            evidence: request.evidence,
            discard: matches!(request.resolution, DlqResolution::Discarded),
        },
    )
    .await
}

struct ReplayObserver {
    sink: Arc<dyn DeadLetterSink>,
    selection: DeadLetterSelection,
    id: String,
    claim: DeadLetterClaim,
}

#[async_trait::async_trait]
impl DispatchObserver for ReplayObserver {
    async fn before_dispatch(&self) -> Result<Option<Reply>, ServerError> {
        match self
            .sink
            .transition(
                &self.selection,
                &self.id,
                &DeadLetterCommand::StartReplay {
                    claim: self.claim.clone(),
                },
            )
            .await
        {
            Ok(result) if result.applied => Ok(None),
            Ok(result) => Ok(Some(observed_replay(result.record))),
            Err(err) => Ok(Some(recovery_error(err))),
        }
    }
    async fn after_dispatch(&self, response: Reply) -> Result<Reply, ServerError> {
        let outcome = serde_json::json!({"http_status":response.0.as_u16(), "body":response.1.0});
        match self
            .sink
            .transition(
                &self.selection,
                &self.id,
                &DeadLetterCommand::CompleteReplay {
                    claim: self.claim.clone(),
                    outcome,
                },
            )
            .await
        {
            Ok(result) => Ok(record_reply(result.record)),
            Err(err) => Ok(recovery_error(err)),
        }
    }
}

fn observed_replay(record: DeadLetterRecord) -> Reply {
    let status = if matches!(record.status, DeadLetterStatus::Replaying { .. }) {
        StatusCode::CONFLICT
    } else {
        StatusCode::OK
    };
    let mut reply = record_reply(record);
    reply.0 = status;
    reply
}

#[utoipa::path(post, path="/v1/dlq/entries/{id}/replay", tag="DLQ", summary="Replay a claimed dead letter", description="Runs the original action through current dispatch authorization, signatures, rate limits, quotas and execution admission. Only one new replay intent can execute. Retries return the recorded result or 409 for an uncertain intent. A 200 response records the dispatch result and does not imply provider success; inspect replay_outcome before acknowledging.", params(("id"=String, Path), ("x-acteon-execution-permits"=Option<String>, Header, description="Current explicit permit references when execution authority is configured")), request_body=DlqTokenRequest, responses((status=200, body=DlqRecord), (status=409, body=DlqRecord), (status=403, body=ErrorResponse), (status=503, body=ErrorResponse)))]
pub async fn replay_entry(
    State(state): State<AppState>,
    Extension(identity): Extension<CallerIdentity>,
    Path(id): Path<String>,
    authentication: Option<Extension<AuthenticatedExecutionConfiguration>>,
    headers: HeaderMap,
    Json(request): Json<DlqTokenRequest>,
) -> Response {
    let sink = match recovery_sink(&state, &identity) {
        Ok(sink) => sink,
        Err(response) => return response.into_response(),
    };
    let scope = selection(&identity);
    let record = match sink.inspect(&scope, &id).await {
        Ok(Some(record)) => record,
        Ok(None) => {
            return error(StatusCode::NOT_FOUND, "dead-letter entry not found").into_response();
        }
        Err(err) => return recovery_error(err).into_response(),
    };
    let claim = token(&identity, request.claim_token);
    if models::claim(&record) != Some(&claim) {
        return error(StatusCode::CONFLICT, "claim does not belong to this caller").into_response();
    }
    if !matches!(record.status, DeadLetterStatus::Claimed { .. }) {
        return observed_replay(record).into_response();
    }
    if record.payload_unavailable {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "payload decryption unavailable; original retained",
        )
        .into_response();
    }
    let context = identity.scope.clone();
    let observer = ReplayObserver {
        sink,
        selection: scope,
        id,
        claim,
    };
    let mut replay_action = record.entry.action;
    state.gateway.sign_server_action(&mut replay_action);
    match dispatch::dispatch_observed(
        DispatchInput {
            state,
            identity,
            query: DispatchQuery::default(),
            authentication,
            headers,
            context,
            request: replay_action.into(),
        },
        Some(&observer),
    )
    .await
    {
        Ok(response) => response.into_response(),
        Err(err) => err.into_response(),
    }
}
