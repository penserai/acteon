use acteon_gateway::Gateway;
use acteon_state::schedules::ScheduleError;
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};

use super::schemas::ErrorResponse;

pub(super) fn error(error: ScheduleError) -> Response {
    let (status, message) = match error {
        ScheduleError::Conflict(message) => (StatusCode::CONFLICT, message),
        ScheduleError::Invalid(message) => (StatusCode::BAD_REQUEST, message),
        ScheduleError::Store(error) => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    };
    (status, Json(ErrorResponse { error: message })).into_response()
}

pub(super) async fn refresh_silences(gateway: &Gateway) {
    if let Err(error) = gateway.load_silences_from_state_store().await {
        tracing::warn!(%error, "silence committed; background refresh will retry");
    }
}

pub(super) async fn refresh_intervals(gateway: &Gateway) {
    if let Err(error) = gateway.load_time_intervals_from_state_store().await {
        tracing::warn!(%error, "time interval committed; background refresh will retry");
    }
}
