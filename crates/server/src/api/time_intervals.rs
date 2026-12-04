//! Time intervals API endpoints.
//!
//! CRUD operations for tenant-scoped time intervals — recurring schedules
//! that rules reference via `mute_time_intervals` / `active_time_intervals`
//! to gate dispatch by wall-clock time. Mirrors Alertmanager's
//! `time_intervals` model so configurations imported from Alertmanager
//! map 1:1.

use crate::auth::context::{ScopedJson, ScopedQuery};
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use tracing::info;
use utoipa::{IntoParams, ToSchema};

use acteon_core::TimeInterval;
use acteon_core::time_interval::{
    DayOfMonthRange, MonthRange, TimeOfDayRange, TimeRange, WeekdayRange, YearRange,
};

use crate::auth::identity::CallerIdentity;
use crate::auth::role::Permission;

use super::AppState;
use super::catalog_page::{self, CatalogQuery};
use super::schedule_mutations;
use super::schemas::ErrorResponse;
use acteon_state::{KeyKind, schedules};

const fn default_limit() -> usize {
    100
}

// ---------------------------------------------------------------------------
// Request / response types
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, Serialize, Clone, ToSchema)]
pub struct TimeOfDayInput {
    /// Start time as `HH:MM` (24-hour clock).
    #[schema(example = "09:00")]
    pub start: String,
    /// End time as `HH:MM`. `24:00` is allowed as an end-of-day sentinel.
    #[schema(example = "17:00")]
    pub end: String,
}

#[derive(Debug, Deserialize, Serialize, Clone, ToSchema)]
pub struct TimeRangeInput {
    /// Time-of-day windows in the interval's location.
    #[serde(default)]
    pub times: Vec<TimeOfDayInput>,
    /// Weekday ranges (1=Mon..7=Sun).
    #[serde(default)]
    pub weekdays: Vec<WeekdayRange>,
    /// Day-of-month ranges. Negative values count from end of month.
    #[serde(default)]
    pub days_of_month: Vec<DayOfMonthRange>,
    /// Month ranges (1..=12).
    #[serde(default)]
    pub months: Vec<MonthRange>,
    /// Year ranges.
    #[serde(default)]
    pub years: Vec<YearRange>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateTimeIntervalRequest {
    /// Stable interval name within the (namespace, tenant) scope.
    #[schema(example = "business-hours")]
    pub name: String,
    /// Namespace this interval belongs to.
    #[schema(example = "prod")]
    #[schema(ignore)]
    pub namespace: String,
    /// Tenant this interval belongs to.
    #[schema(example = "acme")]
    #[schema(ignore)]
    pub tenant: String,
    /// Time ranges; the interval matches if any range matches.
    #[serde(default)]
    pub time_ranges: Vec<TimeRangeInput>,
    /// IANA timezone (e.g. `America/New_York`). Defaults to UTC.
    #[serde(default)]
    pub location: Option<String>,
    /// Optional human-readable description.
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateTimeIntervalRequest {
    /// Replacement time ranges. If `None`, ranges are unchanged.
    #[serde(default)]
    pub time_ranges: Option<Vec<TimeRangeInput>>,
    /// Replacement timezone. If `None`, timezone is unchanged.
    #[serde(default)]
    pub location: Option<String>,
    /// Replacement description. If `None`, description is unchanged.
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TimeIntervalResponse {
    pub name: String,
    pub namespace: String,
    pub tenant: String,
    pub time_ranges: Vec<TimeRange>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub created_by: String,
    pub created_at: chrono::DateTime<Utc>,
    pub updated_at: chrono::DateTime<Utc>,
    /// Whether the interval matches at the moment of the response.
    pub matches_now: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ListTimeIntervalsResponse {
    pub time_intervals: Vec<TimeIntervalResponse>,
    /// Number of results in this page.
    pub count: usize,
    /// Continue even when this page is empty.
    pub next_cursor: Option<String>,
    /// Catalog entries examined within this request's bounded budget.
    pub examined: usize,
    /// Whether discovery is advancing legacy index migration.
    pub index_migration: bool,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct ListTimeIntervalsParams {
    #[serde(default)]
    #[param(ignore)]
    pub namespace: Option<String>,
    #[serde(default)]
    #[param(ignore)]
    pub tenant: Option<String>,
    /// Maximum number of results (1..=100; default: 100).
    #[serde(default = "default_limit")]
    pub limit: usize,
    /// Number of results to skip across pages (default: 0).
    #[serde(default)]
    pub offset: usize,
    /// Opaque continuation; preserve the original limit and offset.
    #[serde(default)]
    pub cursor: Option<String>,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn error_response(status: StatusCode, message: &str) -> axum::response::Response {
    (
        status,
        Json(serde_json::json!(ErrorResponse {
            error: message.to_owned(),
        })),
    )
        .into_response()
}

fn parse_hm(value: &str) -> Result<(u32, u32), String> {
    let (h, m) = value
        .split_once(':')
        .ok_or_else(|| format!("time {value:?} must be HH:MM"))?;
    let hour: u32 = h
        .parse()
        .map_err(|_| format!("invalid hour in {value:?}"))?;
    let minute: u32 = m
        .parse()
        .map_err(|_| format!("invalid minute in {value:?}"))?;
    Ok((hour, minute))
}

fn convert_time_range(input: TimeRangeInput) -> Result<TimeRange, String> {
    let mut times = Vec::with_capacity(input.times.len());
    for t in input.times {
        let (sh, sm) = parse_hm(&t.start)?;
        let (eh, em) = parse_hm(&t.end)?;
        times.push(TimeOfDayRange::from_hm(sh, sm, eh, em)?);
    }
    Ok(TimeRange {
        times,
        weekdays: input.weekdays,
        days_of_month: input.days_of_month,
        months: input.months,
        years: input.years,
    })
}

fn time_interval_to_response(interval: &TimeInterval) -> TimeIntervalResponse {
    TimeIntervalResponse {
        name: interval.name.clone(),
        namespace: interval.namespace.clone(),
        tenant: interval.tenant.clone(),
        time_ranges: interval.time_ranges.clone(),
        location: interval.location.clone(),
        description: interval.description.clone(),
        created_by: interval.created_by.clone(),
        created_at: interval.created_at,
        updated_at: interval.updated_at,
        matches_now: interval.matches_at(Utc::now()),
    }
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

/// `POST /v1/time-intervals` -- create a time interval.
#[utoipa::path(
    post,
    path = "/v1/time-intervals",
    tag = "TimeIntervals",
    summary = "Create a time interval",
    description = "Creates a new tenant-scoped time interval. Rules can reference it from `mute_time_intervals` or `active_time_intervals` to gate dispatch by wall-clock time.",
    request_body(content = CreateTimeIntervalRequest, description = "Time interval definition"),
    responses(
        (status = 201, description = "Time interval created", body = TimeIntervalResponse),
        (status = 400, description = "Validation error", body = ErrorResponse),
        (status = 403, description = "Caller not authorized", body = ErrorResponse),
        (status = 409, description = "Time interval already exists", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    )
)]
pub async fn create_time_interval(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    ScopedJson(req): ScopedJson<CreateTimeIntervalRequest>,
) -> impl IntoResponse {
    if !identity
        .role
        .has_permission(Permission::TimeIntervalsManage)
    {
        return error_response(
            StatusCode::FORBIDDEN,
            "insufficient permissions: time intervals manage requires admin or operator role",
        );
    }
    if !identity.can_manage_scope(&req.tenant, &req.namespace) {
        return error_response(
            StatusCode::FORBIDDEN,
            &format!(
                "forbidden: no grant covers tenant={} namespace={}",
                req.tenant, req.namespace
            ),
        );
    }

    let mut time_ranges = Vec::with_capacity(req.time_ranges.len());
    for tr in req.time_ranges {
        match convert_time_range(tr) {
            Ok(r) => time_ranges.push(r),
            Err(e) => return error_response(StatusCode::BAD_REQUEST, &e),
        }
    }

    let now = Utc::now();
    let interval = TimeInterval {
        name: req.name,
        namespace: req.namespace,
        tenant: req.tenant,
        time_ranges,
        location: req.location,
        description: req.description,
        created_by: identity.id.clone(),
        created_at: now,
        updated_at: now,
    };

    if let Err(e) = interval.validate() {
        return error_response(StatusCode::BAD_REQUEST, &e);
    }

    let gw = state.gateway.as_ref();

    if let Err(error) = schedules::create(gw.state_store().as_ref(), &interval).await {
        return schedule_mutations::error(error);
    }
    schedule_mutations::refresh_intervals(gw).await;

    info!(
        name = %interval.name,
        namespace = %interval.namespace,
        tenant = %interval.tenant,
        "time interval created"
    );
    (
        StatusCode::CREATED,
        Json(serde_json::json!(time_interval_to_response(&interval))),
    )
        .into_response()
}

/// `GET /v1/time-intervals` -- list time intervals.
#[utoipa::path(
    get,
    path = "/v1/time-intervals",
    tag = "TimeIntervals",
    summary = "List time intervals",
    description = "Returns one bounded page of time intervals in the authenticated scope. Follow `next_cursor` even on empty pages, preserving limit and offset.",
    params(ListTimeIntervalsParams),
    responses(
        (status = 200, description = "Time interval list", body = ListTimeIntervalsResponse),
        (status = 400, description = "Invalid pagination query", body = ErrorResponse),
        (status = 403, description = "Scope access denied", body = ErrorResponse),
        (status = 503, description = "Discovery unavailable", body = ErrorResponse),
    )
)]
pub async fn list_time_intervals(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    ScopedQuery(params): ScopedQuery<ListTimeIntervalsParams>,
) -> impl IntoResponse {
    let page = match catalog_page::page::<TimeInterval>(
        state.gateway.state_store().as_ref(),
        &identity,
        CatalogQuery {
            kind: KeyKind::TimeInterval,
            limit: params.limit,
            offset: params.offset,
            cursor: params.cursor.as_deref(),
            filters: serde_json::Value::Null,
        },
        |_| true,
    )
    .await
    {
        Ok(page) => page,
        Err(response) => return response,
    };

    let time_intervals: Vec<TimeIntervalResponse> =
        page.entries.iter().map(time_interval_to_response).collect();
    let count = time_intervals.len();
    (
        StatusCode::OK,
        Json(ListTimeIntervalsResponse {
            time_intervals,
            count,
            next_cursor: page.next_cursor,
            examined: page.examined,
            index_migration: page.index_migration,
        }),
    )
        .into_response()
}

/// `GET /v1/time-intervals/{name}` -- fetch one.
#[utoipa::path(
    get,
    path = "/v1/time-intervals/{name}",
    tag = "TimeIntervals",
    summary = "Get a time interval",
    description = "Returns the named time interval scoped to the given namespace and tenant.",
    params(
        ("name" = String, description = "Interval name"),
    ),
    responses(
        (status = 200, description = "Time interval", body = TimeIntervalResponse),
        (status = 403, description = "Caller not authorized", body = ErrorResponse),
        (status = 404, description = "Time interval not found", body = ErrorResponse),
    )
)]
pub async fn get_time_interval(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    crate::auth::context::ScopedPath((namespace, tenant, name)): crate::auth::context::ScopedPath<
        (String, String, String),
    >,
) -> impl IntoResponse {
    let gw = state.gateway.as_ref();
    let interval = match gw.get_time_interval(&namespace, &tenant, &name).await {
        Ok(Some(i)) => i,
        Ok(None) => {
            return error_response(
                StatusCode::NOT_FOUND,
                &format!("time interval not found: {namespace}/{tenant}/{name}"),
            );
        }
        Err(e) => {
            return error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string());
        }
    };

    if !identity.can_manage_scope(&interval.tenant, &interval.namespace) {
        return error_response(
            StatusCode::FORBIDDEN,
            "forbidden: no grant covers this time interval",
        );
    }

    (
        StatusCode::OK,
        Json(serde_json::json!(time_interval_to_response(&interval))),
    )
        .into_response()
}

/// `PUT /v1/time-intervals/{name}` -- update.
#[utoipa::path(
    put,
    path = "/v1/time-intervals/{name}",
    tag = "TimeIntervals",
    summary = "Update a time interval",
    description = "Replaces time ranges, location, or description. The name and (namespace, tenant) tuple are immutable.",
    params(
        ("name" = String, description = "Interval name"),
    ),
    request_body(content = UpdateTimeIntervalRequest, description = "Partial update"),
    responses(
        (status = 200, description = "Updated interval", body = TimeIntervalResponse),
        (status = 409, description = "Concurrent schedule mutation", body = ErrorResponse),
        (status = 400, description = "Validation error", body = ErrorResponse),
        (status = 403, description = "Caller not authorized", body = ErrorResponse),
        (status = 404, description = "Not found", body = ErrorResponse),
    )
)]
pub async fn update_time_interval(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    crate::auth::context::ScopedPath((namespace, tenant, name)): crate::auth::context::ScopedPath<
        (String, String, String),
    >,
    Json(req): Json<UpdateTimeIntervalRequest>,
) -> impl IntoResponse {
    if !identity
        .role
        .has_permission(Permission::TimeIntervalsManage)
    {
        return error_response(
            StatusCode::FORBIDDEN,
            "insufficient permissions: time intervals manage requires admin or operator role",
        );
    }

    let ranges = match req.time_ranges {
        Some(ranges) => match ranges
            .into_iter()
            .map(convert_time_range)
            .collect::<Result<Vec<_>, _>>()
        {
            Ok(ranges) => Some(ranges),
            Err(error) => return error_response(StatusCode::BAD_REQUEST, &error),
        },
        None => None,
    };
    let gw = state.gateway.as_ref();
    let store = gw.state_store().as_ref();
    for _ in 0..8 {
        let observed = match schedules::load_interval(store, &namespace, &tenant, &name).await {
            Ok(Some(record)) => record,
            Ok(None) => return error_response(StatusCode::NOT_FOUND, "time interval not found"),
            Err(error) => return schedule_mutations::error(error),
        };
        if !identity.can_manage_scope(&observed.value().tenant, &observed.value().namespace) {
            return error_response(
                StatusCode::FORBIDDEN,
                "forbidden: no grant covers this time interval",
            );
        }
        let mut interval = observed.value().clone();
        if let Some(ranges) = &ranges {
            interval.time_ranges.clone_from(ranges);
        }
        if let Some(location) = &req.location {
            interval.location = (!location.is_empty()).then(|| location.clone());
        }
        if let Some(description) = &req.description {
            interval.description = (!description.is_empty()).then(|| description.clone());
        }
        interval.updated_at = Utc::now();
        match schedules::replace_observed(store, &observed, &interval).await {
            Ok(false) => {}
            Err(error) => return schedule_mutations::error(error),
            Ok(true) => {
                schedule_mutations::refresh_intervals(gw).await;
                info!(name = %name, "time interval updated");
                return (
                    StatusCode::OK,
                    Json(serde_json::json!(time_interval_to_response(&interval))),
                )
                    .into_response();
            }
        }
    }
    error_response(
        StatusCode::CONFLICT,
        "time interval changed repeatedly; retry the request",
    )
}

/// `DELETE /v1/time-intervals/{name}` -- delete.
#[utoipa::path(
    delete,
    path = "/v1/time-intervals/{name}",
    tag = "TimeIntervals",
    summary = "Delete a time interval",
    description = "Removes the time interval from both the cache and the state store. Rules that still reference the interval will treat it as 'not found' and proceed.",
    params(
        ("name" = String, description = "Interval name"),
    ),
    responses(
        (status = 204, description = "Deleted"),
        (status = 409, description = "Concurrent schedule mutation", body = ErrorResponse),
        (status = 403, description = "Caller not authorized", body = ErrorResponse),
        (status = 404, description = "Not found", body = ErrorResponse),
    )
)]
pub async fn delete_time_interval(
    State(state): State<AppState>,
    axum::Extension(identity): axum::Extension<CallerIdentity>,
    crate::auth::context::ScopedPath((namespace, tenant, name)): crate::auth::context::ScopedPath<
        (String, String, String),
    >,
) -> impl IntoResponse {
    if !identity
        .role
        .has_permission(Permission::TimeIntervalsManage)
    {
        return error_response(
            StatusCode::FORBIDDEN,
            "insufficient permissions: time intervals manage requires admin or operator role",
        );
    }

    let gw = state.gateway.as_ref();
    let store = gw.state_store().as_ref();
    for _ in 0..8 {
        let observed = match schedules::load_interval(store, &namespace, &tenant, &name).await {
            Ok(Some(record)) => record,
            Ok(None) => return error_response(StatusCode::NOT_FOUND, "time interval not found"),
            Err(error) => return schedule_mutations::error(error),
        };
        if !identity.can_manage_scope(&observed.value().tenant, &observed.value().namespace) {
            return error_response(
                StatusCode::FORBIDDEN,
                "forbidden: no grant covers this time interval",
            );
        }
        match schedules::delete_observed(store, &observed).await {
            Ok(false) => {}
            Err(error) => return schedule_mutations::error(error),
            Ok(true) => {
                schedule_mutations::refresh_intervals(gw).await;
                info!(name = %name, "time interval deleted");
                return StatusCode::NO_CONTENT.into_response();
            }
        }
    }
    error_response(
        StatusCode::CONFLICT,
        "time interval changed repeatedly; retry the request",
    )
}

crate::auth::context::scoped_body!(CreateTimeIntervalRequest);
