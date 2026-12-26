use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;

use super::AppState;
use super::schemas::ErrorResponse;
use crate::auth::identity::CallerIdentity;
use crate::auth::role::Role;

/// `GET /admin/config` -- returns a sanitized view of the server configuration.
///
/// Restricted to administrators. All secrets (API keys, HMAC secrets,
/// approval keys, webhook URLs, and URL credentials/query tokens) are masked.
#[allow(clippy::unused_async)]
pub async fn get_config(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
) -> impl IntoResponse {
    if identity.role != Role::Admin {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!(ErrorResponse {
                error: "insufficient permissions: server configuration requires admin role".into(),
            })),
        )
            .into_response();
    }
    (StatusCode::OK, Json(state.config.clone())).into_response()
}
